//! `F-22`: the overnight-gap gate prices a bot's market entry, through the
//! real `POST /orders` handler. Postgres-gated:
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test gap_gate_it -- --ignored --test-threads=1`.
//!
//! The stub broker serves the captured account frame
//! (`fixtures/alpaca_account.json`: equity 32333.48, so a 5% budget of
//! 1616.67) and answers `POST /v2/orders` with a captured order frame
//! (`fixtures/alpaca_orders.json`), re-keyed to the client order id. The
//! latest-quote route answers the deploy probe's captured SIP frame
//! (`fixtures/alpaca_latest_quote_aapl_sip.json`), re-keyed in symbol, prices
//! and time only. No clock frame has been captured yet, so the clocks answer
//! `market_session_it`'s stub shape, which is not a golden fixture and is
//! replaced by its capture once one lands. The statistics are the
//! consolidator's own `instrument_gap_stats` schema, in a schema of this
//! file's own.
//!
//! SOXL's statistic is p1 -14.44% over 500 gaps: a long of N shares at P is
//! over budget once N x P x 14.44% > 1616.67, which at the stub's ask of
//! 106.1 is N >= 106. 120 shares is a 12,732 order, inside the 25,000
//! notional cap, so only the gate can refuse it.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::response::IntoResponse;
use axum::Router;
use core_api::auth::session::{AuthedUser, ROLE_ADMIN, ROLE_SERVICE};
use core_api::risk::asset::AssetCache;
use core_api::risk::context::RiskLimits;
use core_api::risk::gap_stats::GapStatsCache;
use core_api::submit::alpaca::TradingClient;
use core_api::submit::{router, SubmitState};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

// ---- metrics ---------------------------------------------------------------

/// The process's Prometheus recorder, installed once; every counter the
/// handler emits lands in it. Tests run one at a time (`--test-threads=1`),
/// so a counter's change across one request is that request's.
fn metrics_text() -> String {
    static RENDER: OnceLock<Box<dyn Fn() -> String + Send + Sync>> = OnceLock::new();
    RENDER.get_or_init(|| {
        let handle = common::prom::install().expect("install the test recorder");
        Box::new(move || handle.render())
    })()
}

/// One labelled counter's value, 0 before it is first emitted.
fn counter(name: &str, label: &str) -> u64 {
    let key = format!("{name}{{{label}}} ");
    metrics_text()
        .lines()
        .find_map(|l| l.strip_prefix(&key))
        .map(|v| v.trim().parse::<f64>().unwrap() as u64)
        .unwrap_or(0)
}

fn unknown(reason: &str) -> u64 {
    counter("overnight_gap_unknown", &format!("reason=\"{reason}\""))
}

fn priced(source: &str) -> u64 {
    counter(
        "overnight_gap_priced_total",
        &format!("source=\"{source}\""),
    )
}

fn refused() -> u64 {
    counter("overnight_gap_refused_total", "reason=\"Breach\"")
}

// ---- databases -------------------------------------------------------------

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    // A flat ledger: every case below judges a position opened from zero.
    sqlx::query("TRUNCATE oms_orders, position_adjustments")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

/// The marketdata database, stood in for by its own schema built from the
/// consolidator's migrations (as `gap_check_http_it` builds it), plus the
/// `md_bars_1m` columns `quote_view::last_bar` reads.
async fn md_pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    sqlx::query("CREATE SCHEMA IF NOT EXISTS gap_gate_it")
        .execute(&admin)
        .await
        .unwrap();
    let md = PgPoolOptions::new()
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("SET search_path TO gap_gate_it")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(&url)
        .await
        .unwrap();
    for sql in [
        include_str!("../../consolidator/migrations/0002_instrument_gap_stats.sql"),
        include_str!("../../consolidator/migrations/0003_instrument_gap_stats_upside_tail.sql"),
    ] {
        sqlx::raw_sql(sql).execute(&md).await.unwrap();
    }
    sqlx::query("DROP TABLE IF EXISTS md_bars_1m")
        .execute(&md)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TABLE md_bars_1m (
            ts_open timestamptz NOT NULL, instrument_id text NOT NULL,
            close numeric NOT NULL, ts_open_ns bigint NOT NULL, source smallint NOT NULL)",
    )
    .execute(&md)
    .await
    .unwrap();
    sqlx::query("TRUNCATE instrument_gap_stats")
        .execute(&md)
        .await
        .unwrap();
    md
}

/// SOXL's measured tails (`F-11`), 500 gaps, computed a day ago: Known.
async fn known_soxl(md: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO instrument_gap_stats
           (instrument_id, sample_count, window_start_ns, window_end_ns,
            p1_gap_pct, p5_gap_pct, p50_gap_pct, p99_gap_pct, computed_at)
         VALUES ('SOXL.US', 500, 1, 2, -14.44, -6.1, 0.2, 11.2, now() - interval '1 day')",
    )
    .execute(md)
    .await
    .unwrap();
}

/// A stored SIP (source 1) 1m close, opened `age` ago.
async fn bar(md: &sqlx::PgPool, close: &str, age: &str) {
    sqlx::query(
        "INSERT INTO md_bars_1m (ts_open, instrument_id, close, ts_open_ns, source)
         VALUES (now() - $2::interval, 'SOXL.US', $1::numeric,
                 (EXTRACT(EPOCH FROM now() - $2::interval) * 1e9)::bigint, 1)",
    )
    .bind(close)
    .bind(age)
    .execute(md)
    .await
    .unwrap();
}

async fn submission_status(pool: &sqlx::PgPool, client_order_id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT status FROM order_submissions WHERE client_order_id = $1")
        .bind(client_order_id)
        .fetch_optional(pool)
        .await
        .unwrap()
}

// ---- the stub broker -------------------------------------------------------

struct Broker {
    account: AtomicUsize,
    quote: AtomicUsize,
    place: AtomicUsize,
    /// `/v3/clock` and `/v2/clock` reads together.
    clock: AtomicUsize,
    /// The latest quote as `(bid, ask)`, or `None` for a 500.
    touch: Mutex<Option<(&'static str, &'static str)>>,
    /// The `/v3/clock` phase: `core` is the regular session.
    phase: Mutex<&'static str>,
    /// `/v2/clock`'s `is_open`, which the risk engine's freshness check reads.
    open: AtomicBool,
}

/// The captured SIP latest quote (`fixtures/alpaca_latest_quote_aapl_sip.json`)
/// re-keyed in the fields a scenario needs and no others: the symbol, the two
/// prices and the timestamp. Spliced into the captured text, so the prices go
/// out as bare JSON numbers in the shortest form Alpaca writes (no trailing
/// zero: `106.1`, never `106.10`; the scale reaches the 422's text as sent),
/// and the timestamp with nine fractional digits.
fn captured_quote(symbol: &str, bid: &str, ask: &str, t: chrono::DateTime<chrono::Utc>) -> String {
    let t = t.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    [
        ("\"AAPL\"", format!("\"{symbol}\"")),
        ("\"bp\":336.02", format!("\"bp\":{bid}")),
        ("\"ap\":336.09", format!("\"ap\":{ask}")),
        (
            "\"t\":\"2026-10-09T23:59:52.905591117Z\"",
            format!("\"t\":\"{t}\""),
        ),
    ]
    .into_iter()
    .fold(
        include_str!("fixtures/alpaca_latest_quote_aapl_sip.json").to_string(),
        |frame, (from, to)| {
            assert_eq!(frame.matches(from).count(), 1, "{from} in {frame}");
            frame.replacen(from, &to, 1)
        },
    )
}

/// A captured order frame re-keyed to the client order id it answers.
fn captured_order(client_order_id: &str) -> Value {
    let orders: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/alpaca_orders.json")).unwrap();
    let mut o = orders[0].clone();
    o["client_order_id"] = json!(client_order_id);
    o["id"] = json!(format!("broker-{client_order_id}"));
    o
}

async fn spawn_broker() -> (Arc<Broker>, String) {
    let broker = Arc::new(Broker {
        account: AtomicUsize::new(0),
        quote: AtomicUsize::new(0),
        place: AtomicUsize::new(0),
        clock: AtomicUsize::new(0),
        touch: Mutex::new(Some(("105.9", "106.1"))),
        phase: Mutex::new("core"),
        open: AtomicBool::new(true),
    });
    let b = broker.clone();
    let app = Router::new().fallback(move |req: Request| {
        let b = b.clone();
        async move {
            let path = req.uri().path().to_string();
            let method = req.method().clone();
            let now = chrono::Utc::now();
            let later = (now + chrono::Duration::hours(1)).to_rfc3339();
            if method == Method::GET && path == "/v2/account" {
                b.account.fetch_add(1, Ordering::SeqCst);
                let v: Value =
                    serde_json::from_str(include_str!("fixtures/alpaca_account.json")).unwrap();
                return axum::Json(v).into_response();
            }
            if method == Method::GET
                && (path == "/v2/stocks/quotes/latest" || path.ends_with("/latest/quotes"))
            {
                b.quote.fetch_add(1, Ordering::SeqCst);
                let symbol = req
                    .uri()
                    .query()
                    .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("symbols=")))
                    .unwrap_or_default()
                    .replace("%2F", "/");
                let touch = *b.touch.lock().unwrap();
                return match touch {
                    Some((bp, ap)) => (
                        [(axum::http::header::CONTENT_TYPE, "application/json")],
                        captured_quote(&symbol, bp, ap, now),
                    )
                        .into_response(),
                    None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                };
            }
            if method == Method::GET && path == "/v3/clock" {
                b.clock.fetch_add(1, Ordering::SeqCst);
                let phase = *b.phase.lock().unwrap();
                return axum::Json(json!({"clocks": [{
                    "market": {"acronym": "NYSE", "name": "New York Stock Exchange",
                               "timezone": "America/New_York", "mic": "XNYS", "bic": null},
                    "timestamp": now.to_rfc3339(), "is_market_day": true,
                    "next_market_open": later, "next_market_close": later,
                    "phase": phase, "phase_until": later
                }]}))
                .into_response();
            }
            if method == Method::GET && path == "/v2/clock" {
                b.clock.fetch_add(1, Ordering::SeqCst);
                return axum::Json(json!({
                    "timestamp": now.to_rfc3339(), "is_open": b.open.load(Ordering::SeqCst),
                    "next_open": later, "next_close": later
                }))
                .into_response();
            }
            // DECISIONS 23: AMX's own asset object from the paper host's
            // assets census (captured, byte for byte, by the scanner's
            // `assets-census` run; see its fixtures' PROVENANCE.md). AMX is a
            // NYSE stock outside the registry: active, tradable, us_equity.
            if method == Method::GET && path == "/v2/assets/AMX" {
                let line = include_str!(
                    "../../scanner/tests/fixtures/alpaca/assets_census_2026-10-17.ndjson"
                )
                .lines()
                .find(|l| l.contains("\"symbol\":\"AMX\""))
                .expect("AMX is in the captured census");
                return (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    line.to_string(),
                )
                    .into_response();
            }
            if method == Method::POST && path == "/v2/orders" {
                b.place.fetch_add(1, Ordering::SeqCst);
                let bytes = axum::body::to_bytes(req.into_body(), usize::MAX)
                    .await
                    .unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                let coid = body["client_order_id"].as_str().unwrap_or_default();
                return axum::Json(captured_order(coid)).into_response();
            }
            StatusCode::NOT_FOUND.into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service())
            .await
            .unwrap();
    });
    (broker, format!("http://{addr}"))
}

fn state(pool: sqlx::PgPool, base: String, md: sqlx::PgPool) -> SubmitState {
    SubmitState {
        pool,
        client: Arc::new(TradingClient::new(
            base.clone(),
            base,
            "stub-key".to_string(),
            "stub-secret".to_string(),
            Duration::from_millis(1),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )),
        // `connect` only builds a client config; a rejection's fan-out times
        // out against no broker and is logged, never fatal.
        producer: Arc::new(bus::Producer::connect("localhost:9092").unwrap()),
        registry: Arc::new(contracts::registry::Registry::load_default().unwrap()),
        limits: RiskLimits {
            max_notional: Decimal::from(25_000),
            max_qty: None,
        },
        max_quote_age_ns: 30_000_000_000,
        assets: Arc::new(AssetCache::new(Duration::from_secs(60))),
        dynamic_equities: false,
        bot_followed_equities: false,
        quote_cache: None,
        gap_stats: Arc::new(GapStatsCache::new(
            Duration::from_secs(300),
            100,
            Duration::from_secs(60 * 60 * 24 * 30),
        )),
        marketdata_pool: Some(md),
        overnight_gap_kill_pct: Decimal::from(5),
        open_orders: Arc::new(core_api::submit::open_orders_cache::OpenOrdersCache::new(
            Duration::from_secs(60),
        )),
    }
}

/// `POST /orders` as the service principal (bot-runtime's token), injected
/// as `require_auth` would. Returns the client order id it sent.
async fn post_as_bot(st: &SubmitState, body: Value) -> (StatusCode, Value, String) {
    let coid = core_api::submit::order::new_client_order_id();
    let (status, resp) = post_keyed(st, ROLE_SERVICE, body, &coid).await;
    (status, resp, coid)
}

/// `POST /orders` under the client order id `coid`, as a principal of
/// `role`, injected as `require_auth` would.
async fn post_keyed(
    st: &SubmitState,
    role: &str,
    mut body: Value,
    coid: &str,
) -> (StatusCode, Value) {
    body["client_order_id"] = json!(coid);
    let mut req = Request::post("/orders")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    req.extensions_mut().insert(AuthedUser {
        username: if role == ROLE_SERVICE {
            "bot-runtime"
        } else {
            "operator"
        }
        .into(),
        role: role.into(),
        csrf_token: String::new(),
    });
    let resp = router(st.clone()).oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// bot-runtime's regular-hours entry (`sink.rs`, `Protection::Attached`
/// without a take-profit): a market OTO sized by quantity.
fn bot_entry(qty: &str) -> Value {
    json!({
        "instrument_id": "SOXL.US", "side": "buy", "order_type": "market",
        "qty": qty, "time_in_force": "day", "order_class": "oto",
        "stop_loss": { "stop_price": "95" }, "strategy_id": "gap-gate-it",
    })
}

struct Calls {
    account: usize,
    quote: usize,
    place: usize,
    clock: usize,
}

fn calls(b: &Broker) -> Calls {
    Calls {
        account: b.account.load(Ordering::SeqCst),
        quote: b.quote.load(Ordering::SeqCst),
        place: b.place.load(Ordering::SeqCst),
        clock: b.clock.load(Ordering::SeqCst),
    }
}

// ---- cases -----------------------------------------------------------------

/// (a) The defect: before `F-22` this read Unknown (the quote cache holds no
/// equity quote) and was allowed. It is now priced at the ask and refused,
/// with no write-ahead and nothing sent.
#[tokio::test]
#[ignore]
async fn a_bot_market_entry_over_budget_is_refused_at_its_ask() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base, md);
    let (quote0, refused0) = (priced("quote"), refused());

    let (status, body, coid) = post_as_bot(&st, bot_entry("120")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let msg = body["error"].as_str().unwrap_or_default();
    assert!(
        msg.starts_with("overnight_gap_exceeds_daily_kill: 120 SOXL.US"),
        "{msg}"
    );
    assert!(msg.contains("priced at 106.1 (quote)"), "{msg}");
    let c = calls(&broker);
    assert_eq!((c.quote, c.account, c.place), (1, 1, 0));
    assert_eq!(
        submission_status(&pool, &coid).await,
        None,
        "no write-ahead"
    );
    assert_eq!(priced("quote"), quote0 + 1);
    assert_eq!(refused(), refused0 + 1);
}

/// (b) Within budget it is placed, and the gate's quote is the risk
/// engine's: one paced quote read for the whole order, as before `F-22`.
#[tokio::test]
#[ignore]
async fn a_bot_market_entry_within_budget_is_placed_on_one_quote_read() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base, md);
    let quote0 = priced("quote");

    let (status, body, coid) = post_as_bot(&st, bot_entry("10")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let c = calls(&broker);
    assert_eq!(c.quote, 1, "the gate's quote is reused by the risk engine");
    assert_eq!((c.account, c.place), (1, 1));
    assert_eq!(
        submission_status(&pool, &coid).await.as_deref(),
        Some("submitted")
    );
    assert_eq!(priced("quote"), quote0 + 1);
}

/// (c) No quote: the newest stored 1m close prices it, and says so.
#[tokio::test]
#[ignore]
async fn a_failed_quote_read_prices_from_a_current_bar() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    bar(&md, "100", "20 minutes").await;
    bar(&md, "106", "2 minutes").await;
    let (broker, base) = spawn_broker().await;
    *broker.touch.lock().unwrap() = None;
    let st = state(pool.clone(), base, md);
    let bar0 = priced("bar");

    let (status, body, coid) = post_as_bot(&st, bot_entry("120")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let msg = body["error"].as_str().unwrap_or_default();
    assert!(
        msg.contains("priced at 106 (bar)"),
        "the newest close: {msg}"
    );
    let c = calls(&broker);
    // One read, which the SDK retries on a 5xx (3 attempts at most).
    assert!((1..=3).contains(&c.quote), "{}", c.quote);
    assert_eq!((c.account, c.place), (1, 0));
    assert_eq!(submission_status(&pool, &coid).await, None);
    assert_eq!(priced("bar"), bar0 + 1);
}

/// (d) No quote and no bar: counted `NoPrice` and allowed, as every Unknown
/// is (operator, 2026-10-10). The risk engine, given the same failed read
/// rather than a second one, cannot bound the size and refuses it itself.
#[tokio::test]
#[ignore]
async fn no_quote_and_no_bar_is_counted_and_left_to_the_risk_engine() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    let (broker, base) = spawn_broker().await;
    *broker.touch.lock().unwrap() = None;
    let st = state(pool.clone(), base, md);
    let no_price0 = unknown("NoPrice");

    let (status, body, coid) = post_as_bot(&st, bot_entry("120")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["violations"][0]["code"], "unpriced_size", "{body}");
    let c = calls(&broker);
    assert!(
        (1..=3).contains(&c.quote),
        "one read, reused, not re-asked: {}",
        c.quote
    );
    assert_eq!((c.account, c.place), (1, 0));
    assert_eq!(
        submission_status(&pool, &coid).await.as_deref(),
        Some("rejected")
    );
    assert_eq!(unknown("NoPrice"), no_price0 + 1);
}

/// (e) An equity with no statistic is allowed and counted `NoRow`, and the
/// gate spends nothing on it: no account read, and the only quote read is
/// the risk engine's.
#[tokio::test]
#[ignore]
async fn an_equity_without_a_statistic_costs_no_account_read() {
    let pool = pool().await;
    let md = md_pool().await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base, md);
    let no_row0 = unknown("NoRow");

    let (status, body, _) = post_as_bot(&st, bot_entry("120")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "unchecked, allowed: {body}");
    let c = calls(&broker);
    assert_eq!((c.account, c.quote, c.place), (0, 1, 1));
    assert_eq!(unknown("NoRow"), no_row0 + 1);
}

/// (f) Crypto has no overnight gap: answered before any read, so neither
/// the statistics nor the account is asked (before `F-22` the account was).
#[tokio::test]
#[ignore]
async fn crypto_is_not_applicable_before_any_read() {
    let pool = pool().await;
    let md = md_pool().await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base, md);
    let no_row0 = unknown("NoRow");

    let (status, body, _) = post_as_bot(
        &st,
        json!({
            "instrument_id": "BTC-USD.X", "side": "buy", "order_type": "market",
            "qty": "0.001", "time_in_force": "gtc", "protective_stop_px": "60",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let c = calls(&broker);
    assert_eq!((c.account, c.quote, c.place), (0, 1, 1));
    assert_eq!(unknown("NoRow"), no_row0, "not counted as a missing row");
}

/// (g) A limit order is priced at its limit, as before: the gate reads no
/// quote for it.
#[tokio::test]
#[ignore]
async fn a_limit_order_is_priced_at_its_limit() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base, md);
    let limit0 = priced("limit");
    let limit = |qty: &str, px: &str| {
        with_stop(
            json!({
                "instrument_id": "SOXL.US", "side": "buy", "order_type": "limit",
                "qty": qty, "limit_price": px, "time_in_force": "day",
            }),
            "95",
        )
    };

    let (status, body, _) = post_as_bot(&st, limit("120", "106")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let msg = body["error"].as_str().unwrap_or_default();
    assert!(msg.contains("priced at 106 (limit)"), "{msg}");
    let c = calls(&broker);
    assert_eq!((c.quote, c.account, c.place), (0, 1, 0));

    let (status, body, _) = post_as_bot(&st, limit("10", "100")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let c = calls(&broker);
    assert_eq!(c.quote, 1, "the risk engine's read only");
    assert_eq!((c.account, c.place), (2, 1));
    assert_eq!(priced("limit"), limit0 + 2);
}

/// (h) Out of hours a bot's market entry is refused as stale (#90) before
/// the gate reads anything.
#[tokio::test]
#[ignore]
async fn an_out_of_hours_bot_market_entry_is_refused_before_the_gate() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    let (broker, base) = spawn_broker().await;
    *broker.phase.lock().unwrap() = "closed";
    broker.open.store(false, Ordering::SeqCst);
    let st = state(pool.clone(), base, md);

    // Out of hours bot-runtime cannot attach a bracket: the post-fill shape.
    let (status, body, coid) = post_as_bot(
        &st,
        json!({
            "instrument_id": "SOXL.US", "side": "buy", "order_type": "market",
            "qty": "120", "time_in_force": "gtc", "protective_stop_px": "95",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .starts_with("market_closed_for_entry:"),
        "{body}"
    );
    let c = calls(&broker);
    assert_eq!((c.account, c.quote, c.place), (0, 0, 0));
    assert_eq!(submission_status(&pool, &coid).await, None);
}

/// (i) A request refused on its own terms never reaches the gate's reads.
#[tokio::test]
#[ignore]
async fn a_request_refused_on_its_own_terms_never_reaches_the_gate() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base, md);

    let mut orphan = bot_entry("120");
    orphan["strategy_version"] = json!(3);
    orphan.as_object_mut().unwrap().remove("strategy_id");
    let mut unparseable = bot_entry("120");
    unparseable["protective_stop_px"] = json!("ninety-five");
    let wrong_side = json!({
        "instrument_id": "SOXL.US", "side": "buy", "order_type": "limit",
        "qty": "120", "limit_price": "100", "time_in_force": "day",
        "protective_stop_px": "101",
    });
    for (case, body) in [
        ("orphan strategy_version", orphan),
        ("unparseable protective_stop_px", unparseable),
        ("protective stop through the entry", wrong_side),
    ] {
        let (status, resp, coid) = post_as_bot(&st, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{case}: {resp}");
        assert_eq!(submission_status(&pool, &coid).await, None, "{case}");
    }
    let c = calls(&broker);
    assert_eq!((c.account, c.quote, c.place), (0, 0, 0));
}

/// bot-runtime's DCA body (`sink.rs`, `build_buy_body_tagged`): a market buy
/// sized in dollars.
fn dca_buy(notional: &str) -> Value {
    json!({
        "instrument_id": "SOXL.US", "side": "buy", "order_type": "market",
        "notional": notional, "time_in_force": "day",
    })
}

/// (j) `F-29`: a dollar-sized DCA buy is gap-checked, sized at notional /
/// price. Before 2026-10-15 it was `NoSize`, allowed unchecked (operator,
/// 2026-10-10), so this $20,000 buy was placed. At the ask of 106.1 it buys
/// 188.5 SOXL, whose worst case is 20,000 x 14.44% = 2,888 against 1,616.67.
#[tokio::test]
#[ignore]
async fn a_notional_dca_buy_over_budget_is_refused_at_its_ask() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base, md);
    let (no_size0, quote0, refused0) = (unknown("NoSize"), priced("quote"), refused());

    let (status, body, coid) = post_as_bot(&st, dca_buy("20000")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let msg = body["error"].as_str().unwrap_or_default();
    assert!(
        msg.starts_with("overnight_gap_exceeds_daily_kill: $20000 SOXL.US"),
        "{msg}"
    );
    assert!(msg.contains("gap risk of 2888"), "{msg}");
    assert!(msg.contains("priced at 106.1 (quote)"), "{msg}");
    let c = calls(&broker);
    assert_eq!((c.quote, c.account, c.place), (1, 1, 0));
    assert_eq!(
        submission_status(&pool, &coid).await,
        None,
        "no write-ahead"
    );
    assert_eq!(priced("quote"), quote0 + 1);
    assert_eq!(refused(), refused0 + 1);
    assert_eq!(unknown("NoSize"), no_size0, "sized, not skipped");
}

/// (j2) Within budget it is placed, on the one quote read the risk engine
/// reuses: $5,000 is 722 of worst case.
#[tokio::test]
#[ignore]
async fn a_notional_dca_buy_within_budget_is_placed_and_priced() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base, md);
    let quote0 = priced("quote");

    let (status, body, coid) = post_as_bot(&st, dca_buy("5000")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let c = calls(&broker);
    assert_eq!((c.quote, c.account, c.place), (1, 1, 1));
    assert_eq!(
        submission_status(&pool, &coid).await.as_deref(),
        Some("submitted")
    );
    assert_eq!(priced("quote"), quote0 + 1);
}

/// (j3) The case BACKLOG `F-29` named: a DCA buy beside a position. The same
/// $5,000 is refused beside 60 SOXL held: 60 x 106.1 x 14.44% = 919.25 held
/// plus 722 bought is 1,641.25, over 1,616.67. One buy at a time could build
/// an over-budget position before.
#[tokio::test]
#[ignore]
async fn a_notional_dca_buy_beside_a_held_position_counts_the_held() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    hold_soxl(&pool, 60).await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base, md);
    let refused0 = refused();

    let (status, body, _) = post_as_bot(&st, dca_buy("5000")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let msg = body["error"].as_str().unwrap_or_default();
    assert!(msg.contains("gap risk of 1641.25"), "{msg}");
    assert_eq!(calls(&broker).place, 0);
    assert_eq!(refused(), refused0 + 1);
}

/// (j4) The operator's dollar-sized buy over budget is warned and placed, as
/// a share-sized one is: they can see the figures and decide.
#[tokio::test]
#[ignore]
async fn the_operators_notional_buy_over_budget_is_placed() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base, md);
    let refused0 = refused();

    let coid = core_api::submit::order::new_client_order_id();
    let (status, body) = post_keyed(&st, ROLE_ADMIN, dca_buy("20000"), &coid).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(calls(&broker).place, 1);
    assert_eq!(refused(), refused0, "warned, not refused");
}

/// (j5) A dollar-sized order the gate cannot price has no shares to project:
/// it is `NoPrice`, as a share-sized one is, never `NoSize` again.
#[tokio::test]
#[ignore]
async fn an_unpriceable_notional_buy_is_no_price_not_no_size() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    let (broker, base) = spawn_broker().await;
    *broker.touch.lock().unwrap() = None;
    let st = state(pool.clone(), base, md);
    let (no_price0, no_size0) = (unknown("NoPrice"), unknown("NoSize"));

    post_as_bot(&st, dca_buy("20000")).await;
    assert_eq!(unknown("NoPrice"), no_price0 + 1);
    assert_eq!(unknown("NoSize"), no_size0);
}

/// (k) A same-key replay of an entry that was placed and filled is that
/// entry's duplicate 200, answered from its row before the gate. The ledger
/// already holds the first attempt's 60, so a gate that judged the replay
/// would count them twice (120 x 106.10 x 14.44% = 1,838 > 1,616.67) and
/// refuse, and count as refused, an order that was placed. The replay reads
/// nothing from the broker and counts nothing, for a bot and for the operator
/// alike: out of hours not even the session phase #90 reads for a bot.
#[tokio::test]
#[ignore]
async fn a_same_key_replay_of_a_filled_entry_is_its_duplicate_not_a_refusal() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base.clone(), md.clone());

    let (status, body, key) = post_as_bot(&st, bot_entry("60")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "within budget: {body}");
    let broker_order_id = body["broker_order_id"].as_str().unwrap().to_string();
    // Its fill, as the order stream records it: the ledger now holds 60.
    sqlx::query(
        "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin,
                                 qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ($1, $2, 'SOXL.US', 1, 4, 1, 60, 60, 106.10, 1)",
    )
    .bind(&key)
    .bind(&broker_order_id)
    .execute(&pool)
    .await
    .unwrap();
    let placed = calls(&broker);
    assert_eq!((placed.account, placed.quote, placed.place), (1, 1, 1));
    let (refused0, quote0) = (refused(), priced("quote"));

    let is_the_placed_order = |case: &str, status: StatusCode, body: &Value| {
        assert_eq!(status, StatusCode::OK, "{case}: {body}");
        assert_eq!(body["duplicate"], true, "{case}: {body}");
        assert_eq!(body["status"], "submitted", "{case}: {body}");
        assert_eq!(body["client_order_id"], key.as_str(), "{case}: {body}");
        assert_eq!(
            body["broker_order_id"],
            broker_order_id.as_str(),
            "{case}: {body}"
        );
    };
    for (case, role) in [("bot", ROLE_SERVICE), ("operator", ROLE_ADMIN)] {
        let (status, body) = post_keyed(&st, role, bot_entry("60"), &key).await;
        is_the_placed_order(case, status, &body);
    }

    // Out of hours, through a client with no cached clock: the replay is
    // still the placed order, and #90's session-phase read is never made
    // (the clock count below).
    *broker.phase.lock().unwrap() = "closed";
    broker.open.store(false, Ordering::SeqCst);
    let after_hours = state(pool.clone(), base, md);
    let (status, body) = post_keyed(&after_hours, ROLE_SERVICE, bot_entry("60"), &key).await;
    is_the_placed_order("bot, out of hours", status, &body);

    let c = calls(&broker);
    assert_eq!(
        (c.account, c.quote, c.place, c.clock),
        (placed.account, placed.quote, placed.place, placed.clock),
        "a replay reads nothing and places nothing"
    );
    assert_eq!(refused(), refused0, "nothing refused");
    assert_eq!(priced("quote"), quote0, "the replay was never priced");
    assert_eq!(
        submission_status(&pool, &key).await.as_deref(),
        Some("submitted")
    );
}

// ---- F-28: a reducing order --------------------------------------------------

fn reduce_allowed() -> u64 {
    counter(
        "overnight_gap_breach_allowed_total",
        "reason=\"reduces_position\"",
    )
}

/// A plain market order sized by quantity: what reaches `POST /orders` for a
/// partial reduce (the MCP server forwards it verbatim).
fn market(side: &str, qty: &str) -> Value {
    json!({
        "instrument_id": "SOXL.US", "side": side, "order_type": "market",
        "qty": qty, "time_in_force": "day", "strategy_id": "gap-gate-it",
    })
}

/// The same order as a bot's ENTRY: an OTO with its stop leg. A service
/// principal's sized entry must name broker-held protection (`place`, step
/// 3b), so every bot order below that opens or adds is sent in this shape;
/// only the bare reducing sells stay bare, because that rule exempts them.
fn with_stop(mut body: Value, stop: &str) -> Value {
    body["order_class"] = json!("oto");
    body["stop_loss"] = json!({ "stop_price": stop });
    body
}

/// The ledger holds a filled buy of `qty` SOXL, as the order stream records
/// one.
async fn hold_soxl(pool: &sqlx::PgPool, qty: i64) {
    sqlx::query(
        "INSERT INTO oms_orders (order_id, broker_order_id, instrument_id, side, status, origin,
                                 qty, filled_qty, avg_fill_px, ts_ns)
         VALUES ('f28-seed', 'broker-f28-seed', 'SOXL.US', 1, 4, 1, $1, $1, 106.10, 1)",
    )
    .bind(qty)
    .execute(pool)
    .await
    .unwrap();
}

/// (F-28) A long of 150 is already over budget: 150 x 106.1 x 14.44% =
/// 2,298.13 against 1,616.67. Trimming it is placed and counted, from a bot
/// and from the operator, though the remainder still breaches. Adding to it,
/// or flipping it to a short the upside tail puts over budget, is still
/// refused. Before `F-28` the bot's trim was refused 422 like an entry.
#[tokio::test]
#[ignore]
async fn a_reducing_sell_of_an_over_budget_long_is_placed_and_counted() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base, md);
    hold_soxl(&pool, 150).await;
    let (refused0, allowed0) = (refused(), reduce_allowed());

    // (a) A bot trims to 130 (1,991.71: still over budget). Placed.
    let (status, body, coid) = post_as_bot(&st, market("sell", "20")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(calls(&broker).place, 1);
    assert_eq!(
        submission_status(&pool, &coid).await.as_deref(),
        Some("submitted")
    );
    assert_eq!(reduce_allowed(), allowed0 + 1, "counted");
    assert_eq!(refused(), refused0, "not counted as refused");

    // (b) Adding one share is an over-budget entry (2,313.45): refused.
    let (status, body, coid) = post_as_bot(&st, with_stop(market("buy", "1"), "95")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let msg = body["error"].as_str().unwrap_or_default();
    assert!(
        msg.starts_with("overnight_gap_exceeds_daily_kill: 1 SOXL.US"),
        "{msg}"
    );
    assert_eq!(submission_status(&pool, &coid).await, None);

    // (c) A flip is not a reduction, even to a SMALLER position: selling 290
    // leaves a short of 140, which the upside tail (11.2%) prices at
    // 1,663.65, over budget. Refused like any entry. (A flip is an entry to
    // the protection rule too, so it carries a short's stop, above the market.)
    let (status, body, coid) = post_as_bot(&st, with_stop(market("sell", "290"), "120")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let msg = body["error"].as_str().unwrap_or_default();
    assert!(
        msg.starts_with("overnight_gap_exceeds_daily_kill: 290 SOXL.US"),
        "{msg}"
    );
    assert!(msg.contains("gap risk of 1663.648"), "{msg}");
    assert_eq!(submission_status(&pool, &coid).await, None);
    assert_eq!(refused(), refused0 + 2);
    assert_eq!(calls(&broker).place, 1, "neither refused order was sent");

    // (d) The operator's trim is counted the same way.
    let key = core_api::submit::order::new_client_order_id();
    let (status, body) = post_keyed(&st, ROLE_ADMIN, market("sell", "20"), &key).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(reduce_allowed(), allowed0 + 2);
    assert_eq!(calls(&broker).place, 2);
}

/// (F-27) A deep buy limit beside a held position. Holding 105 SOXL
/// (105 x 106.1 x 14.44% = 1,608.67, inside the 1,616.67 budget), a bot buys
/// 10 more at a limit of 50. Before `F-27` the whole result was priced at
/// the limit: 115 x 50 x 14.44% = 830.30, within budget, so it was placed.
/// The held 105 are worth the market, not the order's limit: (105 x 106.1 +
/// 10 x 50) x 14.44% = 1,680.88. Refused, and the refusal names both prices.
/// From flat the same order reads no quote and is priced at its limit, as
/// `a_limit_order_is_priced_at_its_limit` pins.
#[tokio::test]
#[ignore]
async fn a_deep_buy_limit_beside_a_held_position_values_the_held_at_the_market() {
    let pool = pool().await;
    let md = md_pool().await;
    known_soxl(&md).await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base, md);
    hold_soxl(&pool, 105).await;
    let refused0 = refused();

    let (status, body, coid) = post_as_bot(
        &st,
        with_stop(
            json!({
                "instrument_id": "SOXL.US", "side": "buy", "order_type": "limit",
                "qty": "10", "limit_price": "50", "time_in_force": "day",
            }),
            "45",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    let msg = body["error"].as_str().unwrap_or_default();
    assert!(
        msg.starts_with("overnight_gap_exceeds_daily_kill: 10 SOXL.US"),
        "{msg}"
    );
    assert!(msg.contains("gap risk of 1680.8882"), "{msg}");
    assert!(
        msg.contains("priced at 50 (limit); the 105 held at 106.1 (quote)"),
        "{msg}"
    );
    assert_eq!(submission_status(&pool, &coid).await, None);
    assert_eq!(refused(), refused0 + 1);
    let c = calls(&broker);
    assert_eq!(c.quote, 1, "the held part read the market once");
    assert_eq!(c.place, 0);
}

// ---- DECISIONS 23: a bot on a followed equity (#261) -------------------------

/// AMX: a NYSE stock outside the registry (its captured asset object is
/// served by the stub above).
const AMX: &str = "AMX.US";

/// A bot's regular-hours entry on AMX, sized like `bot_entry`.
fn amx_entry(qty: &str) -> Value {
    let mut v = bot_entry(qty);
    v["instrument_id"] = json!(AMX);
    v
}

async fn follow(pool: &sqlx::PgPool, followed: bool) {
    sqlx::query("DELETE FROM followed_equities WHERE instrument_id = $1")
        .bind(AMX)
        .execute(pool)
        .await
        .unwrap();
    if followed {
        sqlx::query(
            "INSERT INTO followed_equities (instrument_id, followed_by, reason, history_state)
             VALUES ($1, 'gap-gate-it', 'operator', 'loaded')",
        )
        .bind(AMX)
        .execute(pool)
        .await
        .unwrap();
    }
}

/// AMX's tails, as gap-stats would store them once the loader measured it.
async fn known_amx(md: &sqlx::PgPool) {
    sqlx::query(
        "INSERT INTO instrument_gap_stats
           (instrument_id, sample_count, window_start_ns, window_end_ns,
            p1_gap_pct, p5_gap_pct, p50_gap_pct, p99_gap_pct, computed_at)
         VALUES ($1, 500, 1, 2, -6.0, -2.5, 0.1, 5.5, now() - interval '1 day')",
    )
    .bind(AMX)
    .execute(md)
    .await
    .unwrap();
}

fn refused_unknown_followed() -> u64 {
    counter(
        "overnight_gap_refused_total",
        "reason=\"unknown_on_followed_equity\"",
    )
}

#[tokio::test]
#[ignore]
async fn an_armed_bot_opens_a_followed_equity_with_a_known_statistic() {
    let pool = pool().await;
    let md = md_pool().await;
    known_amx(&md).await;
    follow(&pool, true).await;
    let (broker, base) = spawn_broker().await;
    let mut st = state(pool.clone(), base, md);
    st.bot_followed_equities = true;

    let (status, body, coid) = post_as_bot(&st, amx_entry("1")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(calls(&broker).place, 1, "it reached the broker");
    assert_eq!(
        submission_status(&pool, &coid).await.as_deref(),
        Some("submitted")
    );
    follow(&pool, false).await;
}

#[tokio::test]
#[ignore]
async fn a_bot_may_not_open_an_equity_nobody_follows() {
    let pool = pool().await;
    let md = md_pool().await;
    known_amx(&md).await;
    follow(&pool, false).await;
    let (broker, base) = spawn_broker().await;
    let mut st = state(pool.clone(), base, md);
    st.bot_followed_equities = true;

    let (status, body, _) = post_as_bot(&st, amx_entry("1")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.to_string().contains("not followed"), "{body}");
    assert_eq!(calls(&broker).place, 0);
}

#[tokio::test]
#[ignore]
async fn a_bot_may_not_open_a_followed_equity_where_it_is_not_armed() {
    let pool = pool().await;
    let md = md_pool().await;
    known_amx(&md).await;
    follow(&pool, true).await;
    let (broker, base) = spawn_broker().await;
    let st = state(pool.clone(), base, md);
    assert!(!st.bot_followed_equities);

    let (status, body, _) = post_as_bot(&st, amx_entry("1")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.to_string().contains("BOT_FOLLOWED_EQUITIES"), "{body}");
    assert_eq!(calls(&broker).place, 0);
    follow(&pool, false).await;
}

/// D2: no statistic for a followed equity refuses a bot's entry, counted
/// apart from the ordinary "unknown, allowed".
#[tokio::test]
#[ignore]
async fn a_bot_entry_on_a_followed_equity_without_a_statistic_is_refused() {
    let pool = pool().await;
    let md = md_pool().await;
    follow(&pool, true).await;
    let (broker, base) = spawn_broker().await;
    let mut st = state(pool.clone(), base, md);
    st.bot_followed_equities = true;
    let (refused0, no_row0) = (refused_unknown_followed(), unknown("NoRow"));

    let (status, body, coid) = post_as_bot(&st, amx_entry("1")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(
        body.to_string()
            .contains("overnight_gap_unknown_on_followed_equity"),
        "{body}"
    );
    assert_eq!(calls(&broker).place, 0);
    assert_eq!(
        submission_status(&pool, &coid).await,
        None,
        "nothing written"
    );
    assert_eq!(refused_unknown_followed(), refused0 + 1);
    assert_eq!(unknown("NoRow"), no_row0 + 1, "still counted as unknown");
    follow(&pool, false).await;
}

/// D2 is the bot's rule only: the operator, on the same followed equity with
/// no statistic, keeps F-11's "unknown, allowed and counted".
#[tokio::test]
#[ignore]
async fn an_operator_order_on_a_followed_equity_without_a_statistic_is_allowed_as_before() {
    let pool = pool().await;
    let md = md_pool().await;
    follow(&pool, true).await;
    let (broker, base) = spawn_broker().await;
    let mut st = state(pool.clone(), base, md);
    st.bot_followed_equities = true;
    st.dynamic_equities = true;
    let refused0 = refused_unknown_followed();

    let coid = core_api::submit::order::new_client_order_id();
    let (status, body) = post_keyed(&st, ROLE_ADMIN, amx_entry("1"), &coid).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(calls(&broker).place, 1);
    assert_eq!(refused_unknown_followed(), refused0);
    follow(&pool, false).await;
}
