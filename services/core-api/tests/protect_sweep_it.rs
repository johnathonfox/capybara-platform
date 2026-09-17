//! Postgres-gated tests of the protection sweep's BROKER traffic (#125), driven
//! through the real `protect::sweep_unprotected` against a stub Alpaca that
//! logs every call in order. Run with a throwaway postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test protect_sweep_it -- --ignored --test-threads=1`.
//!
//! `--test-threads=1` is required: every test TRUNCATEs the shared tables.
//! Nothing here can reach a real broker -- the client's base URL is the stub.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use contracts::proto::orders::Status;
use core_api::risk::request::OrderRequest;
use core_api::submit::alpaca::TradingClient;
use core_api::submit::{db, protect};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sqlx::postgres::PgPoolOptions;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect(&url)
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::query("TRUNCATE order_submissions, order_rejections, oms_orders, position_adjustments")
        .execute(&pool)
        .await
        .unwrap();
    pool
}

// ---------------------------------------------------------------- the stub --

/// What the stub broker holds, and every call made to it, in order.
#[derive(Default)]
struct Book {
    /// Every order, any symbol, as Alpaca would list it.
    orders: Vec<Value>,
    /// Slashless position symbol -> (qty, qty_available), decimal strings.
    positions: HashMap<String, (Decimal, Decimal)>,
    log: Vec<String>,
    next_id: usize,
    /// When the most recent call arrived.
    last_call: Option<tokio::time::Instant>,
    /// Retired-row count at the last ledger probe.
    retired_seen: i64,
    /// Every call takes at least this long, like a paced, remote broker.
    delay: Duration,
    /// Orders that exist (answer by id) but are left out of the symbol's list,
    /// forcing the sweep's per-row `order_status_by_id` fallback.
    unlisted: Vec<String>,
    /// A test contender holds the instrument lock right now; any call that
    /// arrives meanwhile is logged as `OVERLAP`.
    contender_holds: bool,
    /// The symbol's orders read answers 500, like a broker outage.
    fail_order_reads: bool,
}

type Shared = Arc<Mutex<Book>>;

fn order_json(o: &Value) -> Value {
    json!({
        "id": o["id"], "client_order_id": o["client_order_id"],
        "created_at": "2026-09-16T00:00:00Z", "updated_at": "2026-09-16T00:00:00Z",
        "submitted_at": "2026-09-16T00:00:00Z", "filled_at": null, "expired_at": null,
        "canceled_at": null, "failed_at": null, "replaced_at": null, "replaced_by": null,
        "replaces": null, "asset_id": "stub-asset", "symbol": o["symbol"],
        "asset_class": "crypto", "notional": null, "qty": o["qty"],
        "filled_qty": o["filled_qty"], "filled_avg_price": null, "order_class": "simple",
        "type": o["type"], "side": o["side"], "time_in_force": "gtc",
        "limit_price": null, "stop_price": null, "status": o["status"],
        "extended_hours": false, "legs": null, "trail_percent": null,
        "trail_price": null, "hwm": null
    })
}

fn query_param(req: &Request, key: &str) -> Option<String> {
    req.uri().query().and_then(|q| {
        q.split('&').find_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            (k == key).then(|| percent_decode(v))
        })
    })
}

async fn handle(book: Shared, ledger: Option<sqlx::PgPool>, req: Request) -> Response {
    // Ledger probe (property test only): log a `ledger-changed` event ahead of
    // this call whenever the number of retired rows moved since the last one,
    // so a LEDGER change the sweep made shows up in the call order too.
    if let Some(pool) = ledger {
        let retired: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM order_submissions WHERE protection_retired_at IS NOT NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let mut b = book.lock().unwrap();
        if b.retired_seen != retired {
            b.retired_seen = retired;
            b.log.push("ledger-changed".to_string());
        }
    }
    let delay = {
        let mut b = book.lock().unwrap();
        if b.contender_holds {
            b.log.push("OVERLAP".to_string());
        }
        b.delay
    };
    tokio::time::sleep(delay).await;
    book.lock().unwrap().last_call = Some(tokio::time::Instant::now());
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    if method == Method::GET && path == "/v2/orders" {
        let symbol = query_param(&req, "symbols").unwrap_or_default();
        let mut b = book.lock().unwrap();
        b.log.push(format!("orders:{symbol}"));
        if b.fail_order_reads {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let list: Vec<Value> = b
            .orders
            .iter()
            .filter(|o| o["symbol"] == symbol.as_str())
            .filter(|o| !b.unlisted.iter().any(|id| o["id"] == id.as_str()))
            .map(order_json)
            .collect();
        return axum::Json(list).into_response();
    }
    if method == Method::GET && path == "/v2/orders:by_client_order_id" {
        let coid = query_param(&req, "client_order_id").unwrap_or_default();
        let mut b = book.lock().unwrap();
        b.log.push(format!("by_coid:{coid}"));
        return match b
            .orders
            .iter()
            .find(|o| o["client_order_id"] == coid.as_str())
        {
            Some(o) => axum::Json(order_json(o)).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        };
    }
    if let Some(sym) = path.strip_prefix("/v2/positions/") {
        let sym = percent_decode(sym);
        let mut b = book.lock().unwrap();
        b.log.push(format!("position:{sym}"));
        return match b.positions.get(&sym) {
            Some((qty, avail)) => axum::Json(json!({
                "asset_id": "stub-asset", "symbol": sym, "exchange": "CRYPTO",
                "asset_class": "crypto", "avg_entry_price": "60000",
                "qty": qty.to_string(),
                "side": if qty.is_sign_negative() { "short" } else { "long" },
                "qty_available": avail.to_string()
            }))
            .into_response(),
            None => (
                StatusCode::NOT_FOUND,
                axum::Json(json!({"code": 40410000, "message": "position does not exist"})),
            )
                .into_response(),
        };
    }
    if method == Method::POST && path == "/v2/orders" {
        let bytes = axum::body::to_bytes(req.into_body(), 1 << 20)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let mut b = book.lock().unwrap();
        let coid = body["client_order_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        b.log.push(format!("place:{coid}"));
        b.next_id += 1;
        let order = json!({
            "id": format!("stub-{}", b.next_id), "client_order_id": coid,
            "symbol": body["symbol"], "qty": body["qty"], "filled_qty": "0",
            "side": body["side"], "type": body["type"], "status": "new"
        });
        // A resting sell reserves the position, as Alpaca does.
        let qty: Decimal = body["qty"].as_str().unwrap().parse().unwrap();
        let pos_sym = body["symbol"].as_str().unwrap().replace('/', "");
        if let Some((_, avail)) = b.positions.get_mut(&pos_sym) {
            *avail = (*avail - qty).max(Decimal::ZERO);
        }
        b.orders.push(order.clone());
        return axum::Json(order_json(&order)).into_response();
    }
    if let Some(id) = path.strip_prefix("/v2/orders/") {
        let id = id.to_string();
        let mut b = book.lock().unwrap();
        if method == Method::DELETE {
            b.log.push(format!("cancel:{id}"));
            if let Some(o) = b.orders.iter_mut().find(|o| o["id"] == id.as_str()) {
                o["status"] = json!("canceled");
            }
            return StatusCode::NO_CONTENT.into_response();
        }
        b.log.push(format!("by_id:{id}"));
        return match b.orders.iter().find(|o| o["id"] == id.as_str()) {
            Some(o) => axum::Json(json!({"id": o["id"], "status": o["status"],
                                         "filled_qty": o["filled_qty"]}))
            .into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        };
    }
    (
        StatusCode::NOT_IMPLEMENTED,
        Body::from(format!("{method} {path}")),
    )
        .into_response()
}

/// `%XX` and `+` decoding, enough for the symbols and keys the sweep sends.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                out.push(u8::from_str_radix(hex, 16).unwrap());
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap()
}

struct Stub {
    book: Shared,
    deps: protect::ProtectDeps,
}

impl Stub {
    fn log(&self) -> Vec<String> {
        self.book.lock().unwrap().log.clone()
    }
    fn count(&self, prefix: &str) -> usize {
        self.log().iter().filter(|e| e.starts_with(prefix)).count()
    }
}

async fn stub(pool: sqlx::PgPool) -> Stub {
    stub_with(pool, false).await
}

/// `probe_ledger`: also log `ledger-changed` events (see [`handle`]).
async fn stub_with(pool: sqlx::PgPool, probe_ledger: bool) -> Stub {
    let book: Shared = Arc::default();
    let b = book.clone();
    let ledger = probe_ledger.then(|| pool.clone());
    let app = Router::new().fallback(move |req: Request| handle(b.clone(), ledger.clone(), req));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = TradingClient::new(
        base.clone(),
        base,
        "stub-key".to_string(),
        "stub-secret".to_string(),
        Duration::from_millis(1),
        Duration::from_secs(5),
        Duration::from_secs(5),
    );
    Stub {
        book,
        deps: protect::ProtectDeps {
            pool,
            client: Arc::new(client),
            registry: Arc::new(contracts::registry::Registry::load_default().unwrap()),
        },
    }
}

// ------------------------------------------------------------ the ledger --

/// A filled crypto entry that asked for a post-fill stop.
async fn entry(pool: &sqlx::PgPool, coid: &str, instrument: &str, side: &str, qty: &str) {
    let req = OrderRequest {
        instrument_id: instrument.into(),
        side: side.into(),
        order_type: "market".into(),
        qty: Some(qty.into()),
        time_in_force: "gtc".into(),
        protective_stop_px: Some(if side == "buy" { "50000" } else { "70000" }.into()),
        ..Default::default()
    };
    db::write_ahead(pool, coid, &req, None, None).await.unwrap();
    sqlx::query(
        "INSERT INTO oms_orders
           (order_id, broker_order_id, instrument_id, side, status, origin,
            qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns, updated_at)
         VALUES ($1, $1, $2, $3, $4, 1, $5, $5, NULL, NULL, '', 1, now())",
    )
    .bind(coid)
    .bind(instrument)
    .bind(if side == "buy" { 1i16 } else { 2i16 })
    .bind(Status::Filled as i16)
    .bind(qty.parse::<Decimal>().unwrap())
    .execute(pool)
    .await
    .unwrap();
}

/// A live protective stop at the broker, recorded against `coid`.
fn live_stop(book: &Shared, id: &str, coid: &str, symbol: &str, qty: &str) {
    book.lock().unwrap().orders.push(json!({
        "id": id, "client_order_id": format!("{coid}-prot-0"), "symbol": symbol,
        "qty": qty, "filled_qty": "0", "side": "sell", "type": "stop_limit", "status": "new"
    }));
}

fn position(book: &Shared, symbol: &str, qty: &str, avail: &str) {
    book.lock().unwrap().positions.insert(
        symbol.to_string(),
        (qty.parse().unwrap(), avail.parse().unwrap()),
    );
}

// ------------------------------------------------------------------ tests --

/// #125. Three rows on one instrument, each guarded by its own live stop: the
/// state the sweep finds on nearly every pass. It used to read the symbol's
/// orders and its position once PER ROW -- six paced broker calls to learn the
/// same thing three times.
#[tokio::test]
#[ignore]
async fn rows_on_one_instrument_cost_one_read_of_each_kind_when_nothing_changes() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    for (i, coid) in ["capy-a", "capy-b", "capy-c"].iter().enumerate() {
        entry(&pool, coid, "BTC-USD.X", "buy", "0.01").await;
        let id = format!("stop-{i}");
        protect::db::record_placed(&pool, coid, &id).await.unwrap();
        live_stop(&s.book, &id, coid, "BTC/USD", "0.01");
    }
    position(&s.book, "BTCUSD", "0.03", "0");

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!(stats.broker_holds, 3, "every row is guarded: {stats:?}");
    assert_eq!(s.count("orders:"), 1, "one orders read: {:?}", s.log());
    assert_eq!(s.count("position:"), 1, "one position read: {:?}", s.log());
    assert_eq!(s.count("place:") + s.count("cancel:"), 0);
}

/// The same saving on a SLOW broker, where the read pair alone outlasts the
/// epoch budget (the paper account's paced pair takes ~1s). A budget counted
/// from the lock rather than from the read ended every epoch after one row and
/// re-read per row -- caught live on the #161 re-run.
#[tokio::test]
#[ignore]
async fn a_slow_read_does_not_spend_the_epoch_budget() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    s.book.lock().unwrap().delay =
        Duration::from_millis(protect::DEFAULT_SWEEP_LOCK_EPOCH_MS / 2 + 100);
    for (i, coid) in ["capy-a", "capy-b", "capy-c"].iter().enumerate() {
        entry(&pool, coid, "BTC-USD.X", "buy", "0.01").await;
        let id = format!("stop-{i}");
        protect::db::record_placed(&pool, coid, &id).await.unwrap();
        live_stop(&s.book, &id, coid, "BTC/USD", "0.01");
    }
    position(&s.book, "BTCUSD", "0.03", "0");

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!(stats.broker_holds, 3, "{stats:?}");
    assert_eq!(s.count("orders:"), 1, "one orders read: {:?}", s.log());
    assert_eq!(s.count("position:"), 1, "one position read: {:?}", s.log());
}

/// After the sweep PLACES for one row, the next row on the same instrument
/// must act on a fresh read: the order it just rested reserves the position
/// and changes what guards it. Orders are read before the position (#79).
#[tokio::test]
#[ignore]
async fn a_placement_forces_a_re_read_before_the_next_row_acts() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    // An unguarded long, and a SHORT entry whose trade is over (the broker
    // position is on the other side), which sorts after it and so retires
    // AFTER the placement.
    entry(&pool, "capy-long", "BTC-USD.X", "buy", "0.01").await;
    entry(&pool, "capy-short", "BTC-USD.X", "sell", "0.01").await;
    position(&s.book, "BTCUSD", "0.01", "0.01");

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!((stats.placed, stats.retired), (1, 1), "{stats:?}");
    assert_eq!(
        s.log(),
        vec![
            "orders:BTC/USD",
            "position:BTCUSD",
            "place:capy-long-prot-0",
            "orders:BTC/USD",
            "position:BTCUSD",
        ]
    );
}

/// The same rule for a retirement, and in the other order: a row retired
/// ahead of a placement means the placement re-reads first. (`ts_submitted` is
/// whole seconds, so rows written together order by `client_order_id`; the ids
/// here are named in the order the test needs.)
#[tokio::test]
#[ignore]
async fn a_retirement_forces_a_re_read_before_a_later_placement() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1-short", "BTC-USD.X", "sell", "0.01").await;
    entry(&pool, "capy-2-long", "BTC-USD.X", "buy", "0.01").await;
    position(&s.book, "BTCUSD", "0.01", "0.01");

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!((stats.placed, stats.retired), (1, 1), "{stats:?}");
    assert_eq!(
        s.log(),
        vec![
            "orders:BTC/USD",
            "position:BTCUSD",
            "orders:BTC/USD",
            "position:BTCUSD",
            "place:capy-2-long-prot-0",
        ]
    );
}

/// A contender that takes the instrument lock the way a Close or the panic
/// path does (`protect::db::lock_instrument`, bounded), holds it for `hold`
/// with `contender_holds` raised, and reports when it asked and when it got
/// it -- `None` if it never did.
fn contend(
    pool: sqlx::PgPool,
    book: Shared,
    wait: Duration,
    hold: Duration,
) -> tokio::task::JoinHandle<Option<(tokio::time::Instant, tokio::time::Instant)>> {
    tokio::spawn(async move {
        let asked = tokio::time::Instant::now();
        let lock = protect::db::lock_instrument(&pool, "BTC-USD.X", wait)
            .await
            .unwrap()?;
        let got = tokio::time::Instant::now();
        book.lock().unwrap().contender_holds = true;
        tokio::time::sleep(hold).await;
        book.lock().unwrap().contender_holds = false;
        drop(lock);
        Some((asked, got))
    })
}

/// #79 under #125: every broker call the sweep makes is made UNDER the
/// instrument lock. A contender that takes the lock between two of the sweep's
/// read epochs must never see a sweep broker call start while it holds it.
#[tokio::test]
#[ignore]
async fn no_sweep_broker_call_starts_while_a_contender_holds_the_lock() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    s.book.lock().unwrap().delay = Duration::from_millis(150);
    for i in 0..16 {
        let coid = format!("capy-{i:02}");
        entry(&pool, &coid, "BTC-USD.X", "buy", "0.01").await;
        let id = format!("stop-{i}");
        protect::db::record_placed(&pool, &coid, &id).await.unwrap();
        live_stop(&s.book, &id, &coid, "BTC/USD", "0.01");
        s.book.lock().unwrap().unlisted.push(id);
    }
    position(&s.book, "BTCUSD", "0.16", "0");

    let sweep = {
        let deps = s.deps.clone();
        tokio::spawn(async move { protect::sweep_unprotected(&deps).await })
    };
    tokio::time::sleep(Duration::from_millis(400)).await;
    let got = contend(
        pool.clone(),
        s.book.clone(),
        Duration::from_secs(3),
        Duration::from_millis(1000),
    )
    .await
    .unwrap();
    sweep.await.unwrap();

    assert!(got.is_some(), "the contender never got the lock");
    assert_eq!(
        s.count("OVERLAP"),
        0,
        "a sweep broker call started while the contender held the lock: {:?}",
        s.log()
    );
}

/// The CRITICAL #161 review finding. Panic and flatten-all wait a bounded 3s
/// for the instrument lock and then act UNLOCKED. A long group on a slow
/// broker must not hold the lock past that: each read epoch has a wall-clock
/// budget, and the sweep yields between epochs, so a 3s waiter always gets the
/// lock in time -- and never has to proceed without it.
#[tokio::test]
#[ignore]
async fn a_bounded_emergency_waiter_gets_the_lock_during_a_long_slow_group() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    // 30 rows whose recorded stops are only findable by id: one paced call per
    // row, 250ms each, ~8s of broker work in one group.
    s.book.lock().unwrap().delay = Duration::from_millis(250);
    for i in 0..30 {
        let coid = format!("capy-{i:02}");
        entry(&pool, &coid, "BTC-USD.X", "buy", "0.01").await;
        let id = format!("stop-{i}");
        protect::db::record_placed(&pool, &coid, &id).await.unwrap();
        live_stop(&s.book, &id, &coid, "BTC/USD", "0.01");
        s.book.lock().unwrap().unlisted.push(id);
    }
    position(&s.book, "BTCUSD", "0.3", "0");

    let sweep = {
        let deps = s.deps.clone();
        tokio::spawn(async move { protect::sweep_unprotected(&deps).await })
    };
    // Well into the group, then contend exactly as the panic path does.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let got = contend(
        pool.clone(),
        s.book.clone(),
        Duration::from_secs(3),
        Duration::from_millis(50),
    )
    .await
    .unwrap();
    sweep.await.unwrap();

    let (asked, got) = got.expect("the 3s emergency waiter never got the lock");
    assert!(
        got - asked < Duration::from_secs(3),
        "took {:?}",
        got - asked
    );
}

/// The starvation #125 names. Rows were paged oldest first, 100 at a time, so
/// a long-lived instrument with 100 rows kept a NEW unprotected entry on
/// another instrument off the page for as long as it lived. Paging by
/// instrument puts every instrument on a pass.
#[tokio::test]
#[ignore]
async fn a_new_unprotected_entry_is_reached_behind_a_long_lived_instrument() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    for i in 0..protect::db::SWEEP_LIMIT {
        let coid = format!("capy-btc-{i:03}");
        entry(&pool, &coid, "BTC-USD.X", "buy", "0.01").await;
        let id = format!("stop-{i}");
        protect::db::record_placed(&pool, &coid, &id).await.unwrap();
        live_stop(&s.book, &id, &coid, "BTC/USD", "0.01");
    }
    position(&s.book, "BTCUSD", "1", "0");
    entry(&pool, "capy-eth", "ETH-USD.X", "buy", "0.01").await;
    position(&s.book, "ETHUSD", "0.01", "0.01");

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert!(
        s.log().contains(&"place:capy-eth-prot-0".to_string()),
        "the new ETH entry was never reached: {stats:?}"
    );
}

/// Fairness when there are more instruments than a pass can take: the page is
/// least-recently-swept first, so an instrument left off one pass is on the
/// next. `sweep_page` with a limit of 2 over three instruments.
#[tokio::test]
#[ignore]
async fn instruments_left_off_a_pass_lead_the_next_one() {
    let pool = pool().await;
    entry(&pool, "capy-1", "BTC-USD.X", "buy", "0.01").await;
    entry(&pool, "capy-2", "ETH-USD.X", "buy", "0.01").await;
    entry(&pool, "capy-3", "AAPL.US", "buy", "1").await;

    let first = protect::db::sweep_page(&pool, 2, protect::db::SWEEP_ROWS_PER_INSTRUMENT)
        .await
        .unwrap();
    let first_ids: Vec<&str> = first
        .groups
        .iter()
        .map(|g| g.instrument_id.as_str())
        .collect();
    assert_eq!(first_ids, vec!["BTC-USD.X", "ETH-USD.X"], "oldest first");
    assert!(first.truncated);
    for g in &first.groups {
        protect::db::mark_swept(&pool, &g.rows).await.unwrap();
    }

    let second = protect::db::sweep_page(&pool, 2, protect::db::SWEEP_ROWS_PER_INSTRUMENT)
        .await
        .unwrap();
    let second_ids: Vec<&str> = second
        .groups
        .iter()
        .map(|g| g.instrument_id.as_str())
        .collect();
    assert_eq!(second_ids[0], "AAPL.US", "the instrument left off leads");

    // A NEW entry on an already-swept instrument puts that instrument first.
    entry(&pool, "capy-4", "ETH-USD.X", "buy", "0.01").await;
    for g in &second.groups {
        protect::db::mark_swept(&pool, &g.rows).await.unwrap();
    }
    let third = protect::db::sweep_page(&pool, 2, protect::db::SWEEP_ROWS_PER_INSTRUMENT)
        .await
        .unwrap();
    assert_eq!(third.groups[0].instrument_id, "ETH-USD.X");
}

/// The per-instrument cap ROTATES (#161 review): an instrument that stays
/// above it has every row taken within `ceil(rows / free slots)` passes,
/// instead of its oldest rows being deferred forever. And rotating never
/// changes a decision: each side's newest filled row is anchored into every
/// window, so `superseded` over the window equals `superseded` over the full
/// set for every row in it.
#[tokio::test]
#[ignore]
async fn the_per_instrument_window_rotates_without_changing_superseded() {
    let pool = pool().await;
    // Eight rows on one instrument: six buys and two sells, oldest first.
    let sides = ["buy", "sell", "buy", "buy", "sell", "buy", "buy", "buy"];
    let ids: Vec<String> = (0..sides.len()).map(|i| format!("capy-{i}")).collect();
    for (id, side) in ids.iter().zip(sides) {
        entry(&pool, id, "BTC-USD.X", side, "0.01").await;
    }
    let full = protect::db::all_wanted(&pool).await.unwrap();
    let full_keys: Vec<(&str, i16, bool)> = full
        .iter()
        .map(|w| (w.instrument_id.as_str(), w.side, true))
        .collect();
    let full_superseded: HashMap<String, bool> = full
        .iter()
        .map(|w| w.client_order_id.clone())
        .zip(protect::plan::superseded(&full_keys))
        .collect();

    // Cap 4: two anchors (newest buy, newest sell) and two rotating slots, so
    // the six other rows need three passes.
    let mut seen = std::collections::HashSet::new();
    for pass in 0..3 {
        let page = protect::db::sweep_page(&pool, 10, 4).await.unwrap();
        let group = &page.groups[0];
        assert_eq!(group.rows.len(), 4, "pass {pass}");
        assert_eq!(group.deferred, 4, "pass {pass}");
        let window: Vec<&str> = group
            .rows
            .iter()
            .map(|w| w.client_order_id.as_str())
            .collect();
        assert!(
            window.contains(&"capy-7"),
            "newest buy anchored: {window:?}"
        );
        assert!(
            window.contains(&"capy-4"),
            "newest sell anchored: {window:?}"
        );
        let keys: Vec<(&str, i16, bool)> = group
            .rows
            .iter()
            .map(|w| (w.instrument_id.as_str(), w.side, true))
            .collect();
        for (w, sup) in group.rows.iter().zip(protect::plan::superseded(&keys)) {
            assert_eq!(
                sup, full_superseded[&w.client_order_id],
                "pass {pass}: {} decided differently in the window",
                w.client_order_id
            );
            seen.insert(w.client_order_id.clone());
        }
        protect::db::mark_swept(&pool, &group.rows).await.unwrap();
    }
    assert_eq!(seen.len(), ids.len(), "rows never reached: {seen:?}");
}

/// `protection_swept_at` for these rows, in order.
async fn stamps(pool: &sqlx::PgPool, ids: &[&str]) -> Vec<Option<String>> {
    let mut out = Vec::new();
    for id in ids {
        out.push(
            sqlx::query_scalar(
                "SELECT protection_swept_at::text FROM order_submissions WHERE client_order_id = $1",
            )
            .bind(*id)
            .fetch_one(pool)
            .await
            .unwrap(),
        );
    }
    out
}

/// Two instruments: an ETH entry (older, so it would sort first on a tie) and
/// a BTC entry, both unprotected longs.
async fn two_instruments(pool: &sqlx::PgPool, s: &Stub) {
    entry(pool, "capy-1-eth", "ETH-USD.X", "buy", "0.01").await;
    entry(pool, "capy-2-btc", "BTC-USD.X", "buy", "0.01").await;
    position(&s.book, "ETHUSD", "0.01", "0");
    position(&s.book, "BTCUSD", "0.01", "0");
    // Both already guarded, so the pass places nothing on either.
    live_stop(&s.book, "eth-stop", "capy-1-eth", "ETH/USD", "0.01");
    live_stop(&s.book, "btc-stop", "capy-2-btc", "BTC/USD", "0.01");
}

/// #161 re-review HIGH. An instrument the pass could not examine -- its lock
/// was busy -- must keep its old stamp and lead the next page. Stamping it
/// anyway sent the most contended instrument to the back of the rotation every
/// pass: starvation by contention.
#[tokio::test]
#[ignore]
async fn a_busy_instrument_keeps_its_stamp_and_leads_the_next_page() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    two_instruments(&pool, &s).await;
    let held = protect::db::try_lock_instrument(&pool, "BTC-USD.X")
        .await
        .unwrap()
        .expect("free");

    protect::sweep_unprotected(&s.deps).await;
    drop(held);

    assert_eq!(stamps(&pool, &["capy-2-btc"]).await, vec![None]);
    assert!(stamps(&pool, &["capy-1-eth"]).await[0].is_some());
    let next = protect::db::sweep_page(&pool, 10, protect::db::SWEEP_ROWS_PER_INSTRUMENT)
        .await
        .unwrap();
    assert_eq!(next.groups[0].instrument_id, "BTC-USD.X");
}

/// The same for a pass whose broker read FAILED: nothing was examined.
#[tokio::test]
#[ignore]
async fn a_failed_read_keeps_the_stamp_and_leads_the_next_page() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    two_instruments(&pool, &s).await;
    // First pass: both examined and stamped.
    protect::sweep_unprotected(&s.deps).await;
    let before = stamps(&pool, &["capy-1-eth", "capy-2-btc"]).await;
    assert!(before.iter().all(Option::is_some), "{before:?}");

    // Second pass: every orders read fails.
    s.book.lock().unwrap().fail_order_reads = true;
    let stats = protect::sweep_unprotected(&s.deps).await;
    assert_eq!(stats.failed, 2, "{stats:?}");

    assert_eq!(
        stamps(&pool, &["capy-1-eth", "capy-2-btc"]).await,
        before,
        "a pass that examined nothing must not advance the rotation"
    );
}

/// Rows decided before an epoch ends mid-group (the lock went to a waiter and
/// the sweep found it busy) are stamped; rows not yet reached are not, so the
/// instrument leads the next page.
#[tokio::test]
#[ignore]
async fn only_rows_a_read_epoch_decided_are_stamped() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    // ETH sorts first (`ts_submitted` is whole seconds, so ties order by id),
    // so it leads both passes unless the stamping keeps BTC ahead.
    entry(&pool, "a-eth", "ETH-USD.X", "buy", "0.01").await;
    position(&s.book, "ETHUSD", "0.01", "0");
    live_stop(&s.book, "eth-stop", "a-eth", "ETH/USD", "0.01");
    let ids: Vec<String> = (0..12).map(|i| format!("capy-{i:02}")).collect();
    for (i, coid) in ids.iter().enumerate() {
        entry(&pool, coid, "BTC-USD.X", "buy", "0.01").await;
        let id = format!("stop-{i}");
        protect::db::record_placed(&pool, coid, &id).await.unwrap();
        live_stop(&s.book, &id, coid, "BTC/USD", "0.01");
        s.book.lock().unwrap().unlisted.push(id);
    }
    position(&s.book, "BTCUSD", "0.12", "0");

    // A full, uncontended pass first, so every row carries a real stamp and
    // "never swept" cannot be what puts BTC first below.
    protect::sweep_unprotected(&s.deps).await;
    let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let first = stamps(&pool, &refs).await;
    assert!(first.iter().all(Option::is_some), "{first:?}");

    s.book.lock().unwrap().delay = Duration::from_millis(250);
    let sweep = {
        let deps = s.deps.clone();
        tokio::spawn(async move { protect::sweep_unprotected(&deps).await })
    };
    // ETH's group, then into the BTC group; take the lock and keep it past
    // the pass.
    tokio::time::sleep(Duration::from_millis(1400)).await;
    let contender = contend(
        pool.clone(),
        s.book.clone(),
        Duration::from_secs(3),
        Duration::from_secs(6),
    );
    sweep.await.unwrap();
    assert!(
        contender.await.unwrap().is_some(),
        "the contender never got the lock"
    );

    let got = stamps(&pool, &refs).await;
    let decided = got.iter().zip(&first).take_while(|(g, f)| g != f).count();
    assert!(decided > 0, "no row was decided: {got:?}");
    assert!(decided < ids.len(), "every row was re-stamped: {got:?}");
    assert_eq!(
        &got[decided..],
        &first[decided..],
        "rows not reached must keep their old stamp"
    );
    let next = protect::db::sweep_page(&pool, 10, protect::db::SWEEP_ROWS_PER_INSTRUMENT)
        .await
        .unwrap();
    assert_eq!(next.groups[0].instrument_id, "BTC-USD.X");
}

/// A busy instrument costs NO broker call: the group is skipped whole, not
/// row by row.
#[tokio::test]
#[ignore]
async fn a_busy_instrument_is_skipped_without_a_broker_call() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    for coid in ["capy-a", "capy-b"] {
        entry(&pool, coid, "BTC-USD.X", "buy", "0.01").await;
    }
    position(&s.book, "BTCUSD", "0.02", "0.02");
    let held = protect::db::try_lock_instrument(&pool, "BTC-USD.X")
        .await
        .unwrap()
        .expect("free");

    let stats = protect::sweep_unprotected(&s.deps).await;
    drop(held);

    assert_eq!(stats.not_settled, 2, "{stats:?}");
    assert!(s.log().is_empty(), "no broker call: {:?}", s.log());
}

// -------------------------------------------------------------- property --

mod property {
    use super::*;
    use proptest::prelude::*;

    #[derive(Debug, Clone, Copy)]
    enum Recorded {
        None,
        Live,
        Dead,
    }

    fn row() -> impl Strategy<Value = (bool, Recorded)> {
        (
            any::<bool>(),
            prop_oneof![
                Just(Recorded::None),
                Just(Recorded::Live),
                Just(Recorded::Dead)
            ],
        )
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 24, .. ProptestConfig::default() })]

        /// Whatever the group holds, no broker MUTATION (a placement or a
        /// cancel) is ever issued from a read taken before the last CHANGE the
        /// pass made -- a previous mutation, or a retirement in the ledger:
        /// after any change the log shows a fresh orders read, then a fresh
        /// position read, before the next mutation.
        ///
        /// Retirements are what make this bite. Only the newest filled row per
        /// side may arm, so one group rarely issues two broker mutations; it
        /// often retires the other side's rows ahead of a placement.
        #[test]
        #[ignore]
        fn no_mutation_acts_on_a_read_older_than_the_last_change(
            rows in proptest::collection::vec(row(), 1..6),
            long in any::<bool>(),
        ) {
            let rt = tokio::runtime::Runtime::new().unwrap();
            let log = rt.block_on(async {
                let pool = pool().await;
                let s = stub_with(pool.clone(), true).await;
                for (i, (buy, recorded)) in rows.iter().enumerate() {
                    let coid = format!("capy-p{i}");
                    entry(&pool, &coid, "BTC-USD.X", if *buy { "buy" } else { "sell" }, "0.01").await;
                    match recorded {
                        Recorded::None => {}
                        Recorded::Live => {
                            let id = format!("stop-{i}");
                            protect::db::record_placed(&pool, &coid, &id).await.unwrap();
                            live_stop(&s.book, &id, &coid, "BTC/USD", "0.01");
                        }
                        Recorded::Dead => {
                            protect::db::record_placed(&pool, &coid, &format!("gone-{i}"))
                                .await
                                .unwrap();
                        }
                    }
                }
                position(&s.book, "BTCUSD", if long { "0.02" } else { "-0.02" }, "0.02");
                protect::sweep_unprotected(&s.deps).await;
                s.log()
            });

            let mut orders_since_change = false;
            let mut fresh = false;
            for e in &log {
                if e.starts_with("orders:") {
                    orders_since_change = true;
                } else if e.starts_with("position:") {
                    fresh = orders_since_change;
                } else if e == "ledger-changed" {
                    orders_since_change = false;
                    fresh = false;
                } else if e.starts_with("place:") || e.starts_with("cancel:") {
                    prop_assert!(fresh, "mutation {e} acted on a stale read: {log:?}");
                    orders_since_change = false;
                    fresh = false;
                }
            }
        }
    }
}
