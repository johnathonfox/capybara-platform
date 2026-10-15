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
    /// Orders listed on the FIRST orders read only: serving it moves them to
    /// `unlisted`, as newer orders on a busy symbol push an old one past the
    /// newest-500 page between two read epochs (`F-20`).
    unlist_after_first_read: Vec<String>,
    /// By-id lookups of these ids answer 500, like a broker error on that
    /// one call (`F-20`).
    fail_by_id: Vec<String>,
    /// Orders reads served so far (`F-20`).
    orders_reads: usize,
    /// Per order id: whether the Nth orders read lists it (the last value
    /// repeats), as newer orders push an old one past the newest-500 page and
    /// back (`F-20`).
    listing_by_read: HashMap<String, Vec<bool>>,
    /// `(id, n, status)`: after serving the Nth orders read, the order takes
    /// that status, as a stop canceled between two read epochs (`F-20`).
    status_after_read: Vec<(String, usize, &'static str)>,
    /// `(id, status)`: after answering a by-id lookup of the id, the order
    /// takes that status (`F-20`).
    status_after_by_id: Vec<(String, &'static str)>,
    /// A test contender holds the instrument lock right now; any call that
    /// arrives meanwhile is logged as `OVERLAP`.
    contender_holds: bool,
    /// The symbol's orders read answers 500, like a broker outage.
    fail_order_reads: bool,
    /// `POST /v2/orders` answers Alpaca's real `403 40310000` and takes the
    /// symbol's `qty_available` to zero -- the shape of a close whose market
    /// sell reserved the balance between this sweep's position read and its
    /// placement (#168). The 2026-09-16 08:01 ET sequence, reproducible.
    place_403_insufficient_balance: bool,
    /// `POST /v2/orders` is refused but the balance does NOT move -- the
    /// control for the case above. A refusal with the position still free is a
    /// genuine failure and must keep alarming.
    fail_places_leaving_balance: bool,
    /// `POST /v2/orders` answers Alpaca's wash-trade refusal (`403 40310000`,
    /// measured 2026-08-04 when an entry met a resting opposite-side order)
    /// and the balance does not move: a protective stop placed beside a
    /// resting bracket entry can meet it (`F-20`).
    place_403_wash_trade: bool,
    /// Every order body the sweep POSTed, in order.
    placed: Vec<Value>,
    /// When each accepted placement was answered, in order.
    placed_at: Vec<tokio::time::Instant>,
    /// The latest quote the data API answers with, `(bid, ask, age_secs)`;
    /// `None` answers 404, like a symbol with no quote (#165).
    quote: Option<(&'static str, &'static str, i64)>,
    /// Quote reads, counted apart from `log` so the call-order assertions of
    /// the #125 tests are unchanged by the marketability check.
    quote_reads: usize,
    /// The `/v3/clock` phase (`pre`, `core`, `post`, `closed`); `None` answers
    /// 404, which the client reads as "the broker cannot say" without the
    /// backoff retries a 5xx would cost every equity group.
    clock_phase: Option<&'static str>,
}

type Shared = Arc<Mutex<Book>>;

/// An order as Alpaca lists it: every field the book holds passes through
/// (a captured frame verbatim), and the rest take the stub's defaults. By
/// default `order_class` is `""` (the captured wire value for a plain order)
/// and `created_at` is unique to the order, so no two orders pair as one
/// bracket (`F-20`) unless a test gives them the captured shared value.
fn order_json(o: &Value) -> Value {
    let id = o["id"].as_str().unwrap_or_default();
    let created_at = format!(
        "2026-09-16T00:00:00.{:09}Z",
        id.bytes().fold(0u64, |h, b| h
            .wrapping_mul(1_099_511_628_211)
            .wrapping_add(b.into()))
            % 1_000_000_000
    );
    let mut out = json!({
        "id": null, "client_order_id": null,
        "created_at": created_at, "updated_at": "2026-09-16T00:00:00Z",
        "submitted_at": "2026-09-16T00:00:00Z", "filled_at": null, "expired_at": null,
        "canceled_at": null, "failed_at": null, "replaced_at": null, "replaced_by": null,
        "replaces": null, "asset_id": "stub-asset", "symbol": null,
        "asset_class": "crypto", "notional": null, "qty": null,
        "filled_qty": null, "filled_avg_price": null, "order_class": "",
        "type": null, "side": null, "time_in_force": "gtc",
        "limit_price": null, "stop_price": null, "status": null,
        "extended_hours": false, "legs": null, "trail_percent": null,
        "trail_price": null, "hwm": null
    });
    for (k, v) in o.as_object().expect("an order is an object") {
        out[k] = v.clone();
    }
    out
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
    if method == Method::GET
        && (path.ends_with("/latest/quotes") || path == "/v2/stocks/quotes/latest")
    {
        let symbol = query_param(&req, "symbols").unwrap_or_default();
        let mut b = book.lock().unwrap();
        b.quote_reads += 1;
        return match b.quote {
            Some((bid, ask, age_secs)) => {
                let t = chrono::Utc::now() - chrono::Duration::seconds(age_secs);
                let mut quotes = serde_json::Map::new();
                quotes.insert(
                    symbol,
                    json!({"t": t.to_rfc3339(), "bp": bid, "bs": "1", "ap": ask, "as": "1",
                           "bx": null, "ax": null}),
                );
                axum::Json(json!({ "quotes": quotes })).into_response()
            }
            None => StatusCode::NOT_FOUND.into_response(),
        };
    }
    if method == Method::GET && path == "/v3/clock" {
        let b = book.lock().unwrap();
        let Some(phase) = b.clock_phase else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let now = chrono::Utc::now();
        let later = (now + chrono::Duration::hours(1)).to_rfc3339();
        return axum::Json(json!({"clocks": [{
            "market": {"acronym": "NYSE", "name": "New York Stock Exchange",
                       "timezone": "America/New_York", "mic": "XNYS", "bic": null},
            "timestamp": now.to_rfc3339(), "is_market_day": true,
            "next_market_open": later, "next_market_close": later,
            "phase": phase, "phase_until": later
        }]}))
        .into_response();
    }
    if method == Method::GET && path == "/v2/orders" {
        let symbol = query_param(&req, "symbols").unwrap_or_default();
        let mut b = book.lock().unwrap();
        b.log.push(format!("orders:{symbol}"));
        if b.fail_order_reads {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let n = b.orders_reads;
        let list: Vec<Value> = b
            .orders
            .iter()
            .filter(|o| o["symbol"] == symbol.as_str())
            .filter(|o| !b.unlisted.iter().any(|id| o["id"] == id.as_str()))
            .filter(|o| {
                let id = o["id"].as_str().unwrap_or_default();
                b.listing_by_read
                    .get(id)
                    .is_none_or(|v| *v.get(n).or(v.last()).unwrap_or(&true))
            })
            .map(order_json)
            .collect();
        let later = std::mem::take(&mut b.unlist_after_first_read);
        b.unlisted.extend(later);
        let changes: Vec<(String, &'static str)> = b
            .status_after_read
            .iter()
            .filter(|(_, at, _)| *at == n)
            .map(|(id, _, st)| (id.clone(), *st))
            .collect();
        for (id, st) in changes {
            if let Some(o) = b.orders.iter_mut().find(|o| o["id"] == id.as_str()) {
                o["status"] = json!(st);
            }
        }
        b.orders_reads += 1;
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
        if b.fail_places_leaving_balance {
            return StatusCode::UNPROCESSABLE_ENTITY.into_response();
        }
        if b.place_403_wash_trade {
            // As `docs/verification/2026-08-04-r-bl9-protective-stop.md`
            // quotes it (elided there). Nothing downstream reads the text.
            return (
                StatusCode::FORBIDDEN,
                axum::Json(json!({
                    "code": 40310000,
                    "message": "potential wash trade detected … opposite side limit order exists"
                })),
            )
                .into_response();
        }
        if b.place_403_insufficient_balance {
            // The balance went while this placement was in flight. Alpaca's own
            // words, code included -- but note that nothing downstream reads
            // them: `classify_place_failure` re-asks the broker what it holds.
            let sym = body["symbol"].as_str().unwrap_or_default().replace('/', "");
            if let Some((_, avail)) = b.positions.get_mut(&sym) {
                *avail = Decimal::ZERO;
            }
            return (
                StatusCode::FORBIDDEN,
                axum::Json(json!({
                    "code": 40310000,
                    "message": "insufficient balance for BTC (requested: 0.01, available: 0)"
                })),
            )
                .into_response();
        }
        b.next_id += 1;
        let order = json!({
            "id": format!("stub-{}", b.next_id), "client_order_id": coid,
            "symbol": body["symbol"], "qty": body["qty"], "filled_qty": "0",
            "side": body["side"], "type": body["type"], "status": "new"
        });
        // A resting SELL reserves a long position, as Alpaca does. A buy
        // reserves no shares, so a short's `qty_available` does not move.
        let qty: Decimal = body["qty"].as_str().unwrap().parse().unwrap();
        let pos_sym = body["symbol"].as_str().unwrap().replace('/', "");
        if body["side"] == "sell" {
            if let Some((_, avail)) = b.positions.get_mut(&pos_sym) {
                *avail = (*avail - qty).max(Decimal::ZERO);
            }
        }
        b.orders.push(order.clone());
        b.placed.push(body);
        b.placed_at.push(tokio::time::Instant::now());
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
        if b.fail_by_id.contains(&id) {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        let answer = match b.orders.iter().find(|o| o["id"] == id.as_str()) {
            // The whole order, as Alpaca answers `GET /v2/orders/{id}`.
            Some(o) => axum::Json(order_json(o)).into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        };
        let after: Vec<&'static str> = b
            .status_after_by_id
            .iter()
            .filter(|(i, _)| *i == id)
            .map(|(_, st)| *st)
            .collect();
        for st in after {
            if let Some(o) = b.orders.iter_mut().find(|o| o["id"] == id.as_str()) {
                o["status"] = json!(st);
            }
        }
        return answer;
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
            quote_cache: None,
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

/// A live stop on either side, recorded against `coid`.
fn side_stop(book: &Shared, id: &str, coid: &str, symbol: &str, side: &str, qty: &str) {
    book.lock().unwrap().orders.push(json!({
        "id": id, "client_order_id": format!("{coid}-prot-0"), "symbol": symbol,
        "qty": qty, "filled_qty": "0", "side": side, "type": "stop", "status": "new"
    }));
}

/// The `created_at` of each captured bracket group in
/// `fixtures/alpaca_orders.json`: its parent and both legs share it byte for
/// byte, which is what pairs them (`F-20`).
const TQQQ_GROUP: &str = "2026-06-25T02:39:12.423592Z";
const AAPL_GROUP: &str = "2026-06-25T01:16:24.76502Z";

/// Rest a captured bracket group at the stub broker: its parent and both legs,
/// re-keyed only in status, quantity, filled quantity and symbol -- and, for
/// a `short`, mirrored (side and position intent flipped; no short bracket
/// has been captured). `parent` is `(status, qty, filled_qty)`; the legs carry
/// the parent's quantity, unfilled.
fn captured_bracket(
    book: &Shared,
    created_at: &str,
    symbol: &str,
    parent: (&str, &str, &str),
    tp_status: &str,
    sl_status: &str,
    short: bool,
) {
    let all: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/alpaca_orders.json")).unwrap();
    let group: Vec<Value> = all
        .into_iter()
        .filter(|o| o["created_at"] == created_at)
        .collect();
    assert_eq!(group.len(), 3, "{created_at}: parent and both legs");
    let (p_status, qty, p_filled) = parent;
    let flip = |v: &Value| {
        json!(match v.as_str().unwrap_or_default() {
            "buy" => "sell",
            "sell" => "buy",
            "buy_to_open" => "sell_to_open",
            "sell_to_close" => "buy_to_close",
            other => other,
        })
    };
    let mut b = book.lock().unwrap();
    for mut o in group {
        let (status, filled) = match (o["side"].as_str(), o["type"].as_str()) {
            (Some("buy"), _) => (p_status, p_filled),
            (_, Some("stop")) => (sl_status, "0"),
            _ => (tp_status, "0"),
        };
        o["status"] = json!(status);
        o["qty"] = json!(qty);
        o["filled_qty"] = json!(filled);
        o["symbol"] = json!(symbol);
        if short {
            o["side"] = flip(&o["side"]);
            o["position_intent"] = flip(&o["position_intent"]);
        }
        b.orders.push(o);
    }
}

/// Give one entry its own stop level.
async fn stop_px(pool: &sqlx::PgPool, coid: &str, px: &str) {
    sqlx::query("UPDATE order_submissions SET protective_stop_px = $1 WHERE client_order_id = $2")
        .bind(px.parse::<Decimal>().unwrap())
        .bind(coid)
        .execute(pool)
        .await
        .unwrap();
}

/// `(client_order_id, side, qty, stop_price)` of every placement, in order.
fn placements(s: &Stub) -> Vec<(String, String, String, String)> {
    s.book
        .lock()
        .unwrap()
        .placed
        .iter()
        .map(|b| {
            (
                b["client_order_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                b["side"].as_str().unwrap_or_default().to_string(),
                b["qty"].as_str().unwrap_or_default().to_string(),
                b["stop_price"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// `(client_order_id, type, side, qty, time_in_force, position_intent)` of
/// every order POSTed, in order.
fn placed_orders(s: &Stub) -> Vec<(String, String, String, String, String, String)> {
    let field = |b: &Value, k: &str| b[k].as_str().unwrap_or_default().to_string();
    s.book
        .lock()
        .unwrap()
        .placed
        .iter()
        .map(|b| {
            (
                field(b, "client_order_id"),
                field(b, "type"),
                field(b, "side"),
                field(b, "qty"),
                field(b, "time_in_force"),
                field(b, "position_intent"),
            )
        })
        .collect()
}

fn quote(book: &Shared, bid: &'static str, ask: &'static str, age_secs: i64) {
    book.lock().unwrap().quote = Some((bid, ask, age_secs));
}

fn position(book: &Shared, symbol: &str, qty: &str, avail: &str) {
    book.lock().unwrap().positions.insert(
        symbol.to_string(),
        (qty.parse().unwrap(), avail.parse().unwrap()),
    );
}

// ------------------------------------------------------------------ tests --

/// F-18. A SELL entry that only trimmed a long (every crypto sell, and an
/// equity sell that was not a short) must not get a post-fill "stop": the
/// protective order takes the opposite side of the entry, so it would be a
/// BUY that rebuys what was just sold. The fill trigger skips it.
#[tokio::test]
#[ignore]
async fn the_fill_trigger_never_places_against_the_position_it_faces() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-trim", "BTC-USD.X", "sell", "0.01").await;
    position(&s.book, "BTCUSD", "0.02", "0.02"); // still long after the trim
    quote(&s.book, "60000", "60010", 0);

    let out = protect::ensure_protected(&s.deps, "capy-trim").await;

    assert_eq!(out, protect::Protected::NotSettled);
    assert_eq!(s.count("place:"), 0, "nothing placed: {:?}", s.log());
}

/// The mirror: a SELL entry over a short position is a real short entry, and
/// the fill trigger protects it with a buy above the market.
#[tokio::test]
#[ignore]
async fn the_fill_trigger_still_protects_a_sell_entry_over_a_short() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-short", "BTC-USD.X", "sell", "0.01").await;
    position(&s.book, "BTCUSD", "-0.01", "-0.01");
    quote(&s.book, "60000", "60010", 0);

    protect::ensure_protected(&s.deps, "capy-short").await;

    let placed = placements(&s);
    assert_eq!(placed.len(), 1, "one protective order: {:?}", s.log());
    assert_eq!(
        placed[0].1, "buy",
        "a short is protected by a buy: {placed:?}"
    );
}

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
    let stats = sweep.await.unwrap();

    assert!(got.is_some(), "the contender never got the lock: {stats:?}");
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
    let stats = sweep.await.unwrap();

    assert_eq!(stats.uncovered_instruments, 0, "{stats:?}");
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

    // Rows are decided in PROCESSING order (#162): the newest filled row
    // (capy-11) first, then the superseded ones oldest first.
    let processing: Vec<usize> = std::iter::once(ids.len() - 1)
        .chain(0..ids.len() - 1)
        .collect();
    let got = stamps(&pool, &refs).await;
    let decided = processing
        .iter()
        .take_while(|&&j| got[j] != first[j])
        .count();
    assert!(decided > 0, "no row was decided: {got:?}");
    assert!(decided < ids.len(), "every row was re-stamped: {got:?}");
    for &j in &processing[decided..] {
        assert_eq!(
            got[j], first[j],
            "row {j} was not reached and must keep its old stamp: {got:?}"
        );
    }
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

// ------------------------------------------------- superseded exposure --

/// #162. Two fills on one instrument and side. The older entry's stop never
/// landed; the newer one's rests. `superseded` barred the older row from ever
/// arming, while the newer row's stop is sized to its OWN fill -- so the older
/// fill's quantity sat with no broker-held stop, reported as nothing to do.
/// It is armed now, for the exposure nothing covers, at the NEWEST entry's
/// stop level (the current intent; the older level is stale, #80).
#[tokio::test]
#[ignore]
async fn a_superseded_fill_is_protected_at_the_newest_entrys_stop() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1-old", "BTC-USD.X", "buy", "0.01").await;
    entry(&pool, "capy-2-new", "BTC-USD.X", "buy", "0.01").await;
    stop_px(&pool, "capy-1-old", "40000").await;
    stop_px(&pool, "capy-2-new", "50000").await;
    protect::db::record_placed(&pool, "capy-2-new", "stop-new")
        .await
        .unwrap();
    live_stop(&s.book, "stop-new", "capy-2-new", "BTC/USD", "0.01");
    position(&s.book, "BTCUSD", "0.02", "0.01");

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!(
        placements(&s),
        vec![(
            "capy-1-old-prot-0".to_string(),
            "sell".to_string(),
            "0.01".to_string(),
            "50000".to_string()
        )],
        "{stats:?} {:?}",
        s.log()
    );
    assert_eq!((stats.placed, stats.broker_holds), (1, 1), "{stats:?}");
}

/// Neither fill protected: the NEWEST row arms its own fill first, then the
/// superseded row covers what is left -- on a fresh read, at the newest level.
#[tokio::test]
#[ignore]
async fn the_newest_fill_arms_first_and_the_superseded_one_covers_the_rest() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1-old", "BTC-USD.X", "buy", "0.01").await;
    entry(&pool, "capy-2-new", "BTC-USD.X", "buy", "0.01").await;
    stop_px(&pool, "capy-1-old", "40000").await;
    position(&s.book, "BTCUSD", "0.02", "0.02");

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!(
        placements(&s),
        vec![
            (
                "capy-2-new-prot-0".to_string(),
                "sell".to_string(),
                "0.01".to_string(),
                "50000".to_string()
            ),
            (
                "capy-1-old-prot-0".to_string(),
                "sell".to_string(),
                "0.01".to_string(),
                "50000".to_string()
            ),
        ],
        "{stats:?}"
    );
    assert_eq!(
        s.log(),
        vec![
            "orders:BTC/USD",
            "position:BTCUSD",
            "place:capy-2-new-prot-0",
            "orders:BTC/USD",
            "position:BTCUSD",
            "place:capy-1-old-prot-0",
        ]
    );
}

/// A partial existing stop: the superseded row arms only up to its own fill,
/// and the gap no row can close is REPORTED, not silent. The second pass
/// changes nothing, so its read is still fresh at the end and names the gap.
#[tokio::test]
#[ignore]
async fn a_gap_no_row_can_close_is_counted() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1-old", "BTC-USD.X", "buy", "0.01").await;
    entry(&pool, "capy-2-new", "BTC-USD.X", "buy", "0.01").await;
    protect::db::record_placed(&pool, "capy-2-new", "stop-new")
        .await
        .unwrap();
    // Sized against a partly reserved balance when it was placed.
    live_stop(&s.book, "stop-new", "capy-2-new", "BTC/USD", "0.004");
    position(&s.book, "BTCUSD", "0.02", "0.016");

    protect::sweep_unprotected(&s.deps).await;
    assert_eq!(
        placements(&s)
            .iter()
            .map(|p| (p.0.as_str(), p.2.as_str()))
            .collect::<Vec<_>>(),
        vec![("capy-1-old-prot-0", "0.01")]
    );
    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!(placements(&s).len(), 1, "nothing more to place: {stats:?}");
    assert_eq!(
        stats.uncovered_instruments, 1,
        "the 0.006 gap is visible: {stats:?}"
    );
}

/// A SHORT, where a resting buy stop reserves nothing and so `qty_available`
/// never shrinks. Sizing on it alone let a row add a full-size stop beside
/// one that already covered most of the position: more stop quantity than
/// position, which on a trigger flips the account long. Capped at the
/// exposure nothing covers.
#[tokio::test]
#[ignore]
async fn a_short_is_never_protected_past_its_position() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1-old", "AAPL.US", "sell", "2").await;
    entry(&pool, "capy-2-new", "AAPL.US", "sell", "1").await;
    protect::db::record_placed(&pool, "capy-1-old", "stop-old")
        .await
        .unwrap();
    side_stop(&s.book, "stop-old", "capy-1-old", "AAPL", "buy", "1.5");
    position(&s.book, "AAPL", "-2", "-2");

    protect::sweep_unprotected(&s.deps).await;

    assert_eq!(
        placements(&s)
            .iter()
            .map(|p| (p.0.as_str(), p.1.as_str(), p.2.as_str()))
            .collect::<Vec<_>>(),
        vec![("capy-2-new-prot-0", "buy", "0.5")],
        "{:?}",
        s.log()
    );
}

/// The two-fill gap on a short: the superseded sell's quantity gets a buy stop
/// at the newest entry's level.
#[tokio::test]
#[ignore]
async fn a_superseded_short_fill_is_protected() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1-old", "AAPL.US", "sell", "1").await;
    entry(&pool, "capy-2-new", "AAPL.US", "sell", "1").await;
    stop_px(&pool, "capy-1-old", "300").await;
    stop_px(&pool, "capy-2-new", "310").await;
    protect::db::record_placed(&pool, "capy-2-new", "stop-new")
        .await
        .unwrap();
    side_stop(&s.book, "stop-new", "capy-2-new", "AAPL", "buy", "1");
    position(&s.book, "AAPL", "-2", "-2");

    protect::sweep_unprotected(&s.deps).await;

    assert_eq!(
        placements(&s),
        vec![(
            "capy-1-old-prot-0".to_string(),
            "buy".to_string(),
            "1".to_string(),
            "310".to_string()
        )],
        "{:?}",
        s.log()
    );
}

/// #80 still holds: a superseded row whose own trade is over -- the position
/// is only the newer entry's, and its stop covers it -- arms nothing.
#[tokio::test]
#[ignore]
async fn a_superseded_row_whose_trade_is_over_arms_nothing() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1-old", "BTC-USD.X", "buy", "0.01").await;
    entry(&pool, "capy-2-new", "BTC-USD.X", "buy", "0.01").await;
    protect::db::record_placed(&pool, "capy-2-new", "stop-new")
        .await
        .unwrap();
    live_stop(&s.book, "stop-new", "capy-2-new", "BTC/USD", "0.01");
    position(&s.book, "BTCUSD", "0.01", "0");

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert!(placements(&s).is_empty(), "{stats:?} {:?}", s.log());
    assert_eq!(stats.uncovered_instruments, 0, "{stats:?}");
}

// ------------------------------------------------ #165: through the market --

fn sent(
    coid: &str,
    kind: &str,
    side: &str,
    qty: &str,
    tif: &str,
    intent: &str,
) -> (String, String, String, String, String, String) {
    (
        coid.to_string(),
        kind.to_string(),
        side.to_string(),
        qty.to_string(),
        tif.to_string(),
        intent.to_string(),
    )
}

async fn protective_order_id(pool: &sqlx::PgPool, coid: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT protective_order_id FROM order_submissions WHERE client_order_id = $1",
    )
    .bind(coid)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The bug, as measured on Alpaca paper 2026-09-17: a long's stop through the
/// bid was placed as a `stop_limit` that elected at once and rested as an
/// unfillable limit. Within the band (bid 49500: max(3 × 10, 2% × 49500) = 990;
/// the stop is 500 through) it is now closed on the row's own protective key.
#[tokio::test]
#[ignore]
async fn a_long_s_stop_modestly_through_the_bid_closes_the_position_instead() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1", "BTC-USD.X", "buy", "0.01").await;
    position(&s.book, "BTCUSD", "0.01", "0.01");
    quote(&s.book, "49500", "49510", 1);

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!(
        placed_orders(&s),
        vec![sent("capy-1-prot-0", "market", "sell", "0.01", "gtc", "")],
        "{stats:?} {:?}",
        s.log()
    );
    assert_eq!(stats.placed, 1, "{stats:?}");
    // Recorded like the stop it replaces, so a fill retires the row.
    assert!(protective_order_id(&pool, "capy-1").await.is_some());
}

/// Measured 2026-09-17: a sell stop strictly inside the spread elects on the
/// bid at once. So it is through, and closed.
#[tokio::test]
#[ignore]
async fn a_long_s_stop_inside_the_spread_is_through_and_closes() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1", "BTC-USD.X", "buy", "0.01").await;
    position(&s.book, "BTCUSD", "0.01", "0.01");
    quote(&s.book, "49999", "50001", 1);

    protect::sweep_unprotected(&s.deps).await;

    assert_eq!(
        placed_orders(&s),
        vec![sent("capy-1-prot-0", "market", "sell", "0.01", "gtc", "")]
    );
}

/// The band edge on a long: bid 49000, ask 49010, band max(30, 980) = 980.
/// A stop at 49980 (exactly 980 through) closes; at 49980.01 it is refused.
#[tokio::test]
#[ignore]
async fn a_long_closes_at_the_band_edge_and_is_refused_just_past_it() {
    for (stop, closes) in [("49980", true), ("49980.01", false)] {
        let pool = pool().await;
        let s = stub(pool.clone()).await;
        entry(&pool, "capy-1", "BTC-USD.X", "buy", "0.01").await;
        stop_px(&pool, "capy-1", stop).await;
        position(&s.book, "BTCUSD", "0.01", "0.01");
        quote(&s.book, "49000", "49010", 1);

        let stats = protect::sweep_unprotected(&s.deps).await;

        if closes {
            assert_eq!(
                placed_orders(&s),
                vec![sent("capy-1-prot-0", "market", "sell", "0.01", "gtc", "")],
                "{stop}"
            );
        } else {
            assert!(
                placed_orders(&s).is_empty(),
                "{stop}: {:?}",
                placed_orders(&s)
            );
            assert_eq!(stats.failed, 1, "{stop}: {stats:?}");
        }
    }
}

/// The band edge on a short: ask 71010, band max(3 × 10, 2% × 71010) = 1420.2.
/// A stop at 69589.8 closes with a buy; at 69589.79 it is refused.
#[tokio::test]
#[ignore]
async fn a_short_closes_at_the_band_edge_and_is_refused_just_past_it() {
    for (stop, closes) in [("69589.8", true), ("69589.79", false)] {
        let pool = pool().await;
        let s = stub(pool.clone()).await;
        entry(&pool, "capy-1", "BTC-USD.X", "sell", "0.01").await;
        stop_px(&pool, "capy-1", stop).await;
        position(&s.book, "BTCUSD", "-0.01", "-0.01");
        quote(&s.book, "71000", "71010", 1);

        let stats = protect::sweep_unprotected(&s.deps).await;

        if closes {
            assert_eq!(
                placed_orders(&s),
                vec![sent("capy-1-prot-0", "market", "buy", "0.01", "gtc", "")],
                "{stop}"
            );
        } else {
            assert!(
                placed_orders(&s).is_empty(),
                "{stop}: {:?}",
                placed_orders(&s)
            );
            assert_eq!(stats.failed, 1, "{stop}: {stats:?}");
        }
    }
}

/// The typo case the band exists for: a level ten times the bid. Nothing is
/// sent to the broker -- no inert stop, no liquidation -- and the row stays a
/// loud `Failed`, unrecorded, on EVERY pass rather than going quiet after one.
#[tokio::test]
#[ignore]
async fn a_stop_far_through_the_market_is_refused_and_stays_visible_every_pass() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1", "BTC-USD.X", "buy", "0.01").await;
    stop_px(&pool, "capy-1", "490000").await;
    position(&s.book, "BTCUSD", "0.01", "0.01");
    quote(&s.book, "49000", "49010", 1);

    for pass in 1..=2 {
        let stats = protect::sweep_unprotected(&s.deps).await;
        assert!(placed_orders(&s).is_empty(), "pass {pass}: {:?}", s.log());
        assert_eq!(
            (stats.failed, stats.placed),
            (1, 0),
            "pass {pass}: {stats:?}"
        );
    }
    assert!(protective_order_id(&pool, "capy-1").await.is_none());
    assert!(
        !s.log().iter().any(|e| e.starts_with("place:")),
        "{:?}",
        s.log()
    );
}

/// The control: a level below the bid is a real stop, placed as before.
#[tokio::test]
#[ignore]
async fn a_long_s_stop_below_the_bid_is_placed_as_a_stop() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1", "BTC-USD.X", "buy", "0.01").await;
    position(&s.book, "BTCUSD", "0.01", "0.01");
    quote(&s.book, "60000", "60010", 1);

    protect::sweep_unprotected(&s.deps).await;

    assert_eq!(
        placed_orders(&s),
        vec![sent(
            "capy-1-prot-0",
            "stop_limit",
            "sell",
            "0.01",
            "gtc",
            ""
        )]
    );
}

/// A stale or missing quote is no evidence of the market: never close on it.
#[tokio::test]
#[ignore]
async fn a_stale_or_missing_quote_places_the_stop_unchecked() {
    for stale in [true, false] {
        let pool = pool().await;
        let s = stub(pool.clone()).await;
        entry(&pool, "capy-1", "BTC-USD.X", "buy", "0.01").await;
        position(&s.book, "BTCUSD", "0.01", "0.01");
        if stale {
            quote(&s.book, "49500", "49510", 3_600);
        }

        protect::sweep_unprotected(&s.deps).await;

        assert_eq!(
            placed_orders(&s),
            vec![sent(
                "capy-1-prot-0",
                "stop_limit",
                "sell",
                "0.01",
                "gtc",
                ""
            )],
            "stale={stale}"
        );
    }
}

/// An equity through stop within the band (stop 151, bid 150: band
/// max(0.15, 1% × 150) = 1.5) closes only in the regular session. Outside it
/// nothing is sent -- no inert stop, no market close into a shut book -- and the
/// row stays a loud `Failed`.
#[tokio::test]
#[ignore]
async fn an_equity_through_stop_closes_only_in_the_regular_session() {
    for (phase, expect_close) in [
        ("pre", false),
        ("post", false),
        ("closed", false),
        ("core", true),
    ] {
        let pool = pool().await;
        let s = stub(pool.clone()).await;
        entry(&pool, "capy-1", "AAPL.US", "buy", "6").await;
        stop_px(&pool, "capy-1", "151").await;
        position(&s.book, "AAPL", "6", "6");
        quote(&s.book, "150", "150.05", 1);
        s.book.lock().unwrap().clock_phase = Some(phase);

        let stats = protect::sweep_unprotected(&s.deps).await;

        if expect_close {
            assert_eq!(
                placed_orders(&s),
                vec![sent(
                    "capy-1-prot-0",
                    "market",
                    "sell",
                    "6",
                    "day",
                    "sell_to_close"
                )],
                "{phase}"
            );
        } else {
            assert!(
                placed_orders(&s).is_empty(),
                "{phase}: {:?}",
                placed_orders(&s)
            );
            assert_eq!(stats.failed, 1, "{phase}: {stats:?}");
        }
    }
}

/// #162's superseded row arms at the NEWEST entry's level (50000). With the bid
/// at 49200 that level is 800 through, within the 984 band, so the superseded
/// quantity is closed too -- never a through stop.
#[tokio::test]
#[ignore]
async fn a_superseded_row_at_a_through_newest_level_closes_its_quantity() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1-old", "BTC-USD.X", "buy", "0.01").await;
    entry(&pool, "capy-2-new", "BTC-USD.X", "buy", "0.01").await;
    stop_px(&pool, "capy-1-old", "40000").await;
    stop_px(&pool, "capy-2-new", "50000").await;
    protect::db::record_placed(&pool, "capy-2-new", "stop-new")
        .await
        .unwrap();
    live_stop(&s.book, "stop-new", "capy-2-new", "BTC/USD", "0.01");
    position(&s.book, "BTCUSD", "0.02", "0.01");
    quote(&s.book, "49200", "49210", 1);

    protect::sweep_unprotected(&s.deps).await;

    assert_eq!(
        placed_orders(&s),
        vec![sent(
            "capy-1-old-prot-0",
            "market",
            "sell",
            "0.01",
            "gtc",
            ""
        )]
    );
}

#[tokio::test]
#[ignore]
async fn a_short_s_stop_through_the_ask_closes_with_a_buy() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1", "BTC-USD.X", "sell", "0.01").await;
    position(&s.book, "BTCUSD", "-0.01", "-0.01");
    quote(&s.book, "70990", "71000", 1);

    protect::sweep_unprotected(&s.deps).await;

    assert_eq!(
        placed_orders(&s),
        vec![sent("capy-1-prot-0", "market", "buy", "0.01", "gtc", "")]
    );
}

/// `F-33`: the captured IEX stub (bid 0.01, ask 335.99) in the regular
/// session. A long's sell stop at 330 read as 329.99 through, inside the
/// 1,007.94 band the stub's own spread made, and the sweep CLOSED the
/// position at market. Too wide a book to judge, the stop is now placed as
/// before; the short's mirror (a stub ask over its buy stop) likewise.
#[tokio::test]
#[ignore]
async fn a_stub_side_places_the_stop_instead_of_closing_at_market() {
    for (side, qty, stop, bid, ask, want_side, intent) in [
        ("buy", "6", "330", "0.01", "335.99", "sell", "sell_to_close"),
        ("sell", "-6", "340", "335.98", "9999", "buy", "buy_to_close"),
    ] {
        let pool = pool().await;
        let s = stub(pool.clone()).await;
        entry(&pool, "capy-1", "AAPL.US", side, "6").await;
        stop_px(&pool, "capy-1", stop).await;
        position(&s.book, "AAPL", qty, qty);
        quote(&s.book, bid, ask, 1);
        s.book.lock().unwrap().clock_phase = Some("core");

        let stats = protect::sweep_unprotected(&s.deps).await;

        assert_eq!(
            placed_orders(&s),
            vec![sent("capy-1-prot-0", "stop", want_side, "6", "gtc", intent)],
            "{side}: {stats:?} {:?}",
            s.log()
        );
        assert_eq!(stats.placed, 1, "{side}: {stats:?}");
    }
}

// ------------------------------------------- F-20: dormant bracket legs --

/// A dead stop recorded against `coid`, still listed (cancelled at the broker
/// by something other than Close).
fn dead_stop(book: &Shared, id: &str, coid: &str, side: &str, qty: &str) {
    book.lock().unwrap().orders.push(json!({
        "id": id, "client_order_id": format!("{coid}-prot-0"), "symbol": "AAPL",
        "qty": qty, "filled_qty": "0", "side": side, "type": "stop", "status": "canceled"
    }));
}

/// `F-20`, the bug. X filled 2 and its stop was cancelled at the broker; a
/// bracket BUY LIMIT for 2 (Y) rests on the same symbol, its legs `held`. Y's
/// full-size stop leg is dormant until Y fills, so nothing guards X. Before
/// the fix the sweep read Y's leg as covering X (`broker_holds`, nothing
/// placed); now it clears X's dead stop and re-arms it for X's whole fill.
#[tokio::test]
#[ignore]
async fn a_resting_bracket_no_longer_masks_a_dead_recorded_stop() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-x", "AAPL.US", "buy", "2").await;
    protect::db::record_placed(&pool, "capy-x", "x-stop")
        .await
        .unwrap();
    dead_stop(&s.book, "x-stop", "capy-x", "sell", "2");
    captured_bracket(
        &s.book,
        AAPL_GROUP,
        "AAPL",
        ("new", "2", "0"),
        "held",
        "held",
        false,
    );
    position(&s.book, "AAPL", "2", "2");

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!(
        placements(&s)
            .iter()
            .map(|p| (p.0.as_str(), p.1.as_str(), p.2.as_str()))
            .collect::<Vec<_>>(),
        vec![("capy-x-prot-1", "sell", "2")],
        "{stats:?} {:?}",
        s.log()
    );
    assert_eq!((stats.placed, stats.broker_holds), (1, 0), "{stats:?}");
}

/// The control: a FILLED bracket, as captured live (take-profit `new`, stop
/// leg `held`). Its leg is active and guards the position: nothing placed.
#[tokio::test]
#[ignore]
async fn a_filled_bracket_s_held_leg_still_holds() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-y", "AAPL.US", "buy", "2").await;
    captured_bracket(
        &s.book,
        AAPL_GROUP,
        "AAPL",
        ("filled", "2", "2"),
        "new",
        "held",
        false,
    );
    position(&s.book, "AAPL", "2", "0");

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!(s.count("place:"), 0, "{:?}", s.log());
    assert_eq!(stats.broker_holds, 1, "{stats:?}");
    assert_eq!(stats.uncovered_instruments, 0, "{stats:?}");
}

/// The manual-reduce partial, long and short. X filled 2 and lost its stop;
/// a 4-share bracket entry has filled 1, its legs dormant; a manual reduce
/// left the position at 2. When the entry completes its leg covers 4 and the
/// position grows by 3 to 5 -- so X may arm 1, not 2: two would leave 6 of
/// stop on 5 shares, and on a short flip it long when they trigger.
#[tokio::test]
#[ignore]
async fn the_manual_reduce_partial_arms_only_what_the_leg_will_not_cover() {
    for short in [false, true] {
        let pool = pool().await;
        let s = stub(pool.clone()).await;
        let (side, reducing, qty) = if short {
            ("sell", "buy", "-2")
        } else {
            ("buy", "sell", "2")
        };
        entry(&pool, "capy-x", "AAPL.US", side, "2").await;
        protect::db::record_placed(&pool, "capy-x", "x-stop")
            .await
            .unwrap();
        dead_stop(&s.book, "x-stop", "capy-x", reducing, "2");
        captured_bracket(
            &s.book,
            TQQQ_GROUP,
            "AAPL",
            ("partially_filled", "4", "1"),
            "held",
            "held",
            short,
        );
        position(&s.book, "AAPL", qty, qty);

        let stats = protect::sweep_unprotected(&s.deps).await;

        assert_eq!(
            placements(&s)
                .iter()
                .map(|p| (p.0.as_str(), p.1.as_str(), p.2.as_str()))
                .collect::<Vec<_>>(),
            vec![("capy-x-prot-1", reducing, "1")],
            "short={short} {stats:?} {:?}",
            s.log()
        );
    }
}

// ------------------------- F-26: a bracket entry that ended part filled --

/// An equity bracket BUY entry for `qty` AAPL (stop leg at 311.71, as on
/// paper 2026-10-15), recorded ATTACHED, that reached `status` with `filled`
/// shares filled.
async fn bracket_entry(pool: &sqlx::PgPool, coid: &str, qty: &str, filled: &str, status: Status) {
    let req = OrderRequest {
        instrument_id: "AAPL.US".into(),
        side: "buy".into(),
        order_type: "limit".into(),
        limit_price: Some("346.34".into()),
        order_class: "bracket".into(),
        qty: Some(qty.into()),
        time_in_force: "day".into(),
        take_profit: Some(core_api::risk::request::TakeProfit {
            limit_price: "380.97".into(),
        }),
        stop_loss: Some(core_api::risk::request::StopLoss {
            stop_price: "311.71".into(),
            limit_price: None,
        }),
        ..Default::default()
    };
    db::write_ahead(pool, coid, &req, None, None).await.unwrap();
    sqlx::query(
        "INSERT INTO oms_orders
           (order_id, broker_order_id, instrument_id, side, status, origin,
            qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns, updated_at)
         VALUES ($1, $1, 'AAPL.US', 1, $2, 1, $3, $4, NULL, NULL, '', 1, now())",
    )
    .bind(coid)
    .bind(status as i16)
    .bind(qty.parse::<Decimal>().unwrap())
    .bind(filled.parse::<Decimal>().unwrap())
    .execute(pool)
    .await
    .unwrap();
}

/// `F-26`, as measured on paper: a bracket entry filled 3 of 5 and was
/// cancelled, and Alpaca cancelled both legs with it. The fill trigger used
/// to skip every attached entry, trusting the bracket to rest, so the 3
/// shares waited for the next sweep pass (24.6 s on paper). It now runs the
/// sweep's judgement on the instrument at once and arms 3 at the bracket's
/// level.
#[tokio::test]
#[ignore]
async fn the_fill_trigger_protects_a_bracket_entry_cancelled_part_filled() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    bracket_entry(&pool, "capy-b", "5", "3", Status::Canceled).await;
    captured_bracket(
        &s.book,
        AAPL_GROUP,
        "AAPL",
        ("canceled", "5", "3"),
        "canceled",
        "canceled",
        false,
    );
    position(&s.book, "AAPL", "3", "3");

    let out = protect::ensure_protected(&s.deps, "capy-b").await;

    assert!(
        matches!(out, protect::Protected::Placed(_)),
        "{out:?} {:?}",
        s.log()
    );
    assert_eq!(
        placements(&s),
        vec![(
            "capy-b-prot-0".to_string(),
            "sell".to_string(),
            "3".to_string(),
            "311.71".to_string()
        )],
        "{:?}",
        s.log()
    );
}

/// The 2 ms before the legs' own cancel (or an expiry nobody has measured):
/// the parent is dead, its legs still `held`. Never activated, they guard
/// nothing, and the fill trigger arms the 3 shares. Before `F-26` the stop
/// leg read as active: `BrokerHolds`, and nothing was placed.
#[tokio::test]
#[ignore]
async fn held_legs_under_a_dead_parent_do_not_hold_the_fill_trigger_back() {
    for status in [Status::Canceled, Status::Expired] {
        let pool = pool().await;
        let s = stub(pool.clone()).await;
        bracket_entry(&pool, "capy-b", "5", "3", status).await;
        let parent = if status == Status::Canceled {
            "canceled"
        } else {
            "expired"
        };
        captured_bracket(
            &s.book,
            AAPL_GROUP,
            "AAPL",
            (parent, "5", "3"),
            "held",
            "held",
            false,
        );
        position(&s.book, "AAPL", "3", "3");

        protect::ensure_protected(&s.deps, "capy-b").await;

        assert_eq!(
            placements(&s)
                .iter()
                .map(|p| p.2.as_str())
                .collect::<Vec<_>>(),
            vec!["3"],
            "{status:?} {:?}",
            s.log()
        );
    }
}

/// The control for a dead parent: legs that had moved past `held` (the
/// take-profit `new` beside its stop, the active OCO shape) still guard.
/// The fill trigger's sweep finds them and places nothing.
#[tokio::test]
#[ignore]
async fn a_dead_parent_s_activated_legs_still_hold() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    bracket_entry(&pool, "capy-b", "5", "3", Status::Canceled).await;
    captured_bracket(
        &s.book,
        AAPL_GROUP,
        "AAPL",
        ("canceled", "5", "3"),
        "new",
        "held",
        false,
    );
    position(&s.book, "AAPL", "3", "0");

    let out = protect::ensure_protected(&s.deps, "capy-b").await;

    assert_eq!(out, protect::Protected::BrokerHolds, "{:?}", s.log());
    assert_eq!(s.count("place:"), 0, "{:?}", s.log());
}

/// Rest the captured group as a bracket entry still filling 3 of 5 (legs
/// `held`), its parent keyed `coid` as the ledger knows it.
fn listed_still_filling(book: &Shared, coid: &str) {
    captured_bracket(
        book,
        AAPL_GROUP,
        "AAPL",
        ("partially_filled", "5", "3"),
        "held",
        "held",
        false,
    );
    let mut b = book.lock().unwrap();
    let parent = b.orders.iter_mut().find(|o| o["side"] == "buy").unwrap();
    parent["client_order_id"] = json!(coid);
}

/// `F-26`, the second paper run (38750008791): the trade stream reported the
/// entry `canceled`, but the broker's order list still showed it
/// `partially_filled` with its legs `held` 0.9 s later, and the fill
/// trigger's sweep left the 3 shares to those legs. The trigger now waits
/// for the list to show the entry ended, then arms the 3.
#[tokio::test]
#[ignore]
async fn the_fill_trigger_waits_for_the_order_list_to_show_the_cancel() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    bracket_entry(&pool, "capy-b", "5", "3", Status::Canceled).await;
    listed_still_filling(&s.book, "capy-b");
    position(&s.book, "AAPL", "3", "3");
    let book = s.book.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(900)).await;
        for o in book.lock().unwrap().orders.iter_mut() {
            o["status"] = json!("canceled");
        }
    });

    let out = protect::ensure_protected(&s.deps, "capy-b").await;

    assert!(
        matches!(out, protect::Protected::Placed(_)),
        "{out:?} {:?}",
        s.log()
    );
    assert_eq!(
        placements(&s)
            .iter()
            .map(|p| p.2.as_str())
            .collect::<Vec<_>>(),
        vec!["3"],
        "{:?}",
        s.log()
    );
    assert!(
        s.count("orders:") >= 3,
        "it re-read the list: {:?}",
        s.log()
    );
}

/// The wait is bounded. A list that never catches up stops it at
/// `FILL_PROTECTION_LIST_CATCH_UP_MS`; the sweep then judges what it reads
/// (still filling: nothing armed), and the periodic pass checks again.
#[tokio::test]
#[ignore]
async fn the_fill_trigger_stops_waiting_for_a_list_that_never_catches_up() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    bracket_entry(&pool, "capy-b", "5", "3", Status::Canceled).await;
    listed_still_filling(&s.book, "capy-b");
    position(&s.book, "AAPL", "3", "3");
    std::env::set_var("FILL_PROTECTION_LIST_CATCH_UP_MS", "600");

    let started = std::time::Instant::now();
    let out = protect::ensure_protected(&s.deps, "capy-b").await;
    let took = started.elapsed();
    std::env::remove_var("FILL_PROTECTION_LIST_CATCH_UP_MS");

    assert!(took < Duration::from_secs(3), "bounded: {took:?}");
    assert!(!matches!(out, protect::Protected::Placed(_)), "{out:?}");
    assert_eq!(s.count("place:"), 0, "{:?}", s.log());
}

// --------------- F-37: a bracket leg that ended after its entry filled --

/// The OMS row of a bracket leg: an EXTERNAL order (the broker minted its
/// id), sell side, on AAPL.
async fn external_leg(pool: &sqlx::PgPool, coid: &str, status: Status) {
    sqlx::query(
        "INSERT INTO oms_orders
           (order_id, broker_order_id, instrument_id, side, status, origin,
            qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns, updated_at)
         VALUES ($1, $1, 'AAPL.US', 2, $2, $3, 5, 0, NULL, NULL, '', 1, now())",
    )
    .bind(coid)
    .bind(status as i16)
    .bind(contracts::proto::orders::Origin::External as i16)
    .execute(pool)
    .await
    .unwrap();
}

/// Key the captured group's stop leg as `coid`.
fn key_stop_leg(book: &Shared, coid: &str) {
    let mut b = book.lock().unwrap();
    let leg = b.orders.iter_mut().find(|o| o["type"] == "stop").unwrap();
    leg["client_order_id"] = json!(coid);
}

/// `F-37`, three paper runs of five on 2026-10-15: a cancel lost the race to
/// the entry's last fill. The entry FILLED (its fill trigger rightly trusted
/// the legs), then Alpaca cancelled both legs 1.1 s later, and the position
/// waited up to 58.5 s for the periodic pass. Now the stop leg's own
/// `canceled` event sweeps the instrument at once. Here the order list also
/// lags (the leg still `held` for 0.6 s), and the sweep waits for it.
#[tokio::test]
#[ignore]
async fn a_leg_cancelled_after_its_entry_filled_is_swept_at_once() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    bracket_entry(&pool, "capy-b", "5", "5", Status::Filled).await;
    captured_bracket(
        &s.book,
        AAPL_GROUP,
        "AAPL",
        ("filled", "5", "5"),
        "canceled",
        "held",
        false,
    );
    key_stop_leg(&s.book, "leg-sl");
    external_leg(&pool, "leg-sl", Status::Canceled).await;
    position(&s.book, "AAPL", "5", "5");
    let book = s.book.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(600)).await;
        let mut b = book.lock().unwrap();
        let leg = b
            .orders
            .iter_mut()
            .find(|o| o["client_order_id"] == "leg-sl")
            .unwrap();
        leg["status"] = json!("canceled");
    });

    // The leg's sweep runs in a task of its own (the OMS consumer does not
    // wait on it): wait for its placement.
    protect::ensure_protected(&s.deps, "leg-sl").await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while s.count("place:") == 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert_eq!(
        placements(&s),
        vec![(
            "capy-b-prot-0".to_string(),
            "sell".to_string(),
            "5".to_string(),
            "311.71".to_string()
        )],
        "{:?}",
        s.log()
    );
}

/// The controls. An order that ends on an instrument still guarded (the
/// filled bracket's take-profit `new` beside its `held` stop) arms nothing;
/// an order that has not ended, or one the OMS has never seen, costs no
/// broker call at all.
#[tokio::test]
#[ignore]
async fn an_order_ending_beside_a_guarded_position_arms_nothing() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    bracket_entry(&pool, "capy-b", "5", "5", Status::Filled).await;
    captured_bracket(
        &s.book,
        AAPL_GROUP,
        "AAPL",
        ("filled", "5", "5"),
        "new",
        "held",
        false,
    );
    position(&s.book, "AAPL", "5", "0");
    external_leg(&pool, "ext-1", Status::Canceled).await;

    // Each sweep runs in a task of its own: give it time to finish.
    let settle = || tokio::time::sleep(Duration::from_millis(1500));
    protect::ensure_protected(&s.deps, "ext-1").await;
    settle().await;
    assert!(
        s.count("orders:") > 0,
        "the instrument was swept: {:?}",
        s.log()
    );
    assert_eq!(s.count("place:"), 0, "{:?}", s.log());

    s.book.lock().unwrap().log.clear();
    external_leg(&pool, "ext-2", Status::Accepted).await;
    protect::ensure_protected(&s.deps, "ext-2").await;
    protect::ensure_protected(&s.deps, "never-seen").await;
    settle().await;
    assert!(s.log().is_empty(), "no broker call: {:?}", s.log());
}

/// A bracket entry that FILLED: its legs are active, so the fill trigger
/// still leaves it alone, without a single broker call.
#[tokio::test]
#[ignore]
async fn the_fill_trigger_still_leaves_a_filled_bracket_entry_alone() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    bracket_entry(&pool, "capy-b", "5", "5", Status::Filled).await;
    captured_bracket(
        &s.book,
        AAPL_GROUP,
        "AAPL",
        ("filled", "5", "5"),
        "new",
        "held",
        false,
    );
    position(&s.book, "AAPL", "5", "0");

    let out = protect::ensure_protected(&s.deps, "capy-b").await;

    assert_eq!(out, protect::Protected::NotSettled);
    assert!(s.log().is_empty(), "no broker call: {:?}", s.log());
}

/// Recorded stops that have fallen off the symbol's newest-orders page and
/// together cover the position, found live by id in DIFFERENT read epochs:
/// every call outlasts the epoch budget, so the first row's lookup spends the
/// first epoch and the second row's is made on a re-read whose page holds
/// neither stop. The end-of-pass report judges that re-read, so it credits
/// the first stop only because each new epoch carries in what earlier ones
/// found (`F-20`); judged on the page alone it named the covered position
/// uncovered. Each stop is looked up once. The control: the same stops at
/// half size leave half the position uncovered, and that IS reported.
#[tokio::test]
#[ignore]
async fn an_off_page_recorded_stop_is_credited_by_the_uncovered_report() {
    for (stop_qty, available, uncovered) in [("1", "0", 0), ("0.5", "1", 1)] {
        let pool = pool().await;
        let s = stub(pool.clone()).await;
        s.book.lock().unwrap().delay =
            Duration::from_millis(protect::DEFAULT_SWEEP_LOCK_EPOCH_MS + 100);
        for coid in ["capy-1", "capy-2"] {
            entry(&pool, coid, "AAPL.US", "buy", "1").await;
            let id = format!("{coid}-stop");
            protect::db::record_placed(&pool, coid, &id).await.unwrap();
            side_stop(&s.book, &id, coid, "AAPL", "sell", stop_qty);
            s.book.lock().unwrap().unlisted.push(id);
        }
        position(&s.book, "AAPL", "2", available);

        let stats = protect::sweep_unprotected(&s.deps).await;

        assert_eq!(stats.broker_holds, 2, "{stats:?}");
        assert_eq!(s.count("by_id:"), 2, "each looked up once: {:?}", s.log());
        assert!(
            s.count("orders:") >= 2,
            "the lookups span read epochs: {:?}",
            s.log()
        );
        assert_eq!(s.count("place:"), 0, "{:?}", s.log());
        assert_eq!(
            stats.uncovered_instruments,
            uncovered,
            "stops {stop_qty}: {stats:?} {:?}",
            s.log()
        );
    }
}

/// The ORDER half of the off-page credit (`F-20`). A SHORT of 2 on a busy
/// symbol: the OLDER, superseded entry owns a live buy stop for 2 that has
/// fallen off the page; the newest entry has no stop, or one found dead by id.
/// The newest row runs first (#162) and may arm, so it is judged only after
/// every remaining row's off-page stop has been looked up: it finds the
/// position covered. Judged on the page alone it armed a buy stop for 2 beside
/// the live 2 -- 4 of buy stops on a 2-share short, which a run-up flips long.
#[tokio::test]
#[ignore]
async fn a_short_row_judged_before_the_owner_of_an_off_page_stop_does_not_over_arm() {
    for newest_has_dead_stop in [false, true] {
        let pool = pool().await;
        let s = stub(pool.clone()).await;
        entry(&pool, "capy-1-old", "AAPL.US", "sell", "2").await;
        entry(&pool, "capy-2-new", "AAPL.US", "sell", "2").await;
        protect::db::record_placed(&pool, "capy-1-old", "stop-old")
            .await
            .unwrap();
        side_stop(&s.book, "stop-old", "capy-1-old", "AAPL", "buy", "2");
        s.book.lock().unwrap().unlisted.push("stop-old".to_string());
        if newest_has_dead_stop {
            protect::db::record_placed(&pool, "capy-2-new", "stop-new")
                .await
                .unwrap();
            dead_stop(&s.book, "stop-new", "capy-2-new", "buy", "2");
            s.book.lock().unwrap().unlisted.push("stop-new".to_string());
        }
        position(&s.book, "AAPL", "-2", "-2");

        let stats = protect::sweep_unprotected(&s.deps).await;

        assert!(
            placements(&s).is_empty(),
            "dead={newest_has_dead_stop} {stats:?} {:?}",
            s.log()
        );
        assert_eq!(stats.broker_holds, 2, "{stats:?}");
        assert_eq!(
            s.count("by_id:"),
            1 + usize::from(newest_has_dead_stop),
            "each looked up once: {:?}",
            s.log()
        );
        assert_eq!(stats.uncovered_instruments, 0, "{stats:?}");
    }
}

/// The EPOCH half of the off-page credit (`F-20`). A SHORT of 3 from four
/// 1-share sells (one share bought back by hand). The newest row and the two
/// oldest each own a live 1-share buy stop that has fallen off the page; the
/// third row, which has none, runs last. The by-id lookups outlast the epoch
/// budget, so it is judged on a re-read whose page holds none of the three.
/// It finds the position covered only because every new epoch carries in what
/// earlier ones found; judged on the re-read alone it armed a fourth buy stop
/// on a 3-share short.
#[tokio::test]
#[ignore]
async fn a_short_does_not_over_arm_after_an_epoch_boundary_beside_off_page_stops() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    s.book.lock().unwrap().delay = Duration::from_millis(200);
    // Processing order (#162): capy-4 (newest), then capy-1, capy-2, capy-3.
    for coid in ["capy-1", "capy-2", "capy-3", "capy-4"] {
        entry(&pool, coid, "AAPL.US", "sell", "1").await;
        if coid != "capy-3" {
            let id = format!("{coid}-stop");
            protect::db::record_placed(&pool, coid, &id).await.unwrap();
            side_stop(&s.book, &id, coid, "AAPL", "buy", "1");
            s.book.lock().unwrap().unlisted.push(id);
        }
    }
    position(&s.book, "AAPL", "-3", "-3");

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert!(placements(&s).is_empty(), "{stats:?} {:?}", s.log());
    assert_eq!(stats.broker_holds, 4, "{stats:?}");
    assert_eq!(s.count("by_id:"), 3, "each looked up once: {:?}", s.log());
    assert!(
        s.count("orders:") >= 2,
        "the stopless row was judged on a re-read: {:?}",
        s.log()
    );
    assert_eq!(stats.uncovered_instruments, 0, "{stats:?}");
}

/// The in-epoch append. A SHORT of 2: the newest entry's recorded buy stop
/// for 2 has fallen off the page, the older entry has no stop. The newest row
/// finds its stop live by id; the older row, judged in the same epoch, must
/// count it. Judged on the page alone it armed a buy stop for 1 beside the 2
/// -- a buy stop reserves no shares, so `qty_available` never stopped it.
#[tokio::test]
#[ignore]
async fn a_short_does_not_over_arm_beside_a_stop_found_off_the_page() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-1-old", "AAPL.US", "sell", "1").await;
    entry(&pool, "capy-2-new", "AAPL.US", "sell", "2").await;
    protect::db::record_placed(&pool, "capy-2-new", "stop-new")
        .await
        .unwrap();
    side_stop(&s.book, "stop-new", "capy-2-new", "AAPL", "buy", "2");
    s.book.lock().unwrap().unlisted.push("stop-new".to_string());
    position(&s.book, "AAPL", "-2", "-2");

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert!(placements(&s).is_empty(), "{stats:?} {:?}", s.log());
    assert_eq!(stats.broker_holds, 2, "{stats:?}");
    assert_eq!(s.count("by_id:"), 1, "{:?}", s.log());
    assert_eq!(s.count("orders:"), 1, "one read epoch: {:?}", s.log());
    assert_eq!(stats.uncovered_instruments, 0, "{stats:?}");
}

/// A by-id lookup that FAILS (`F-20`). One row owns a live stop that has
/// fallen off the page, and its lookup answers 500; the other row has no
/// stop. On a SHORT that stop may be live and nothing else caps a buy stop:
/// the stopless row must not arm (it would put 3 of buy stops on a 2-share
/// short). It fails loudly instead and stays for the next pass, whether the
/// owner runs after it (its stop looked up for it, #162 order) or before it
/// (decided already, failed on its own lookup). The control, a LONG: the
/// owner's live sell stop reserves its 2 shares, `qty_available` reads the 1
/// left and caps the arm, so the stopless row still arms its 1.
#[tokio::test]
#[ignore]
async fn a_short_row_does_not_arm_while_another_row_s_stop_lookup_fails() {
    // (short, the owner is the newest row and so runs first)
    for (short, owner_first) in [(true, false), (true, true), (false, true)] {
        let pool = pool().await;
        let s = stub(pool.clone()).await;
        let (side, stop_side) = if short {
            ("sell", "buy")
        } else {
            ("buy", "sell")
        };
        let (owner, stopless) = if owner_first {
            ("capy-2-new", "capy-1-old")
        } else {
            ("capy-1-old", "capy-2-new")
        };
        // Written oldest first: the newest runs first (#162).
        for coid in ["capy-1-old", "capy-2-new"] {
            let fill = if coid == owner { "2" } else { "1" };
            entry(&pool, coid, "AAPL.US", side, fill).await;
        }
        protect::db::record_placed(&pool, owner, "stop-own")
            .await
            .unwrap();
        side_stop(&s.book, "stop-own", owner, "AAPL", stop_side, "2");
        {
            let mut b = s.book.lock().unwrap();
            b.unlisted.push("stop-own".to_string());
            b.fail_by_id.push("stop-own".to_string());
        }
        if short {
            // One share bought back by hand: the live 2 already covers it.
            position(&s.book, "AAPL", "-2", "-2");
        } else {
            position(&s.book, "AAPL", "3", "1");
        }

        let stats = protect::sweep_unprotected(&s.deps).await;

        let want: Vec<(String, String, String)> = if short {
            vec![]
        } else {
            vec![(format!("{stopless}-prot-0"), "sell".into(), "1".into())]
        };
        assert_eq!(
            placements(&s)
                .into_iter()
                .map(|p| (p.0, p.1, p.2))
                .collect::<Vec<_>>(),
            want,
            "short={short} owner_first={owner_first} {stats:?} {:?}",
            s.log()
        );
        // The owner fails on its own lookup either way; on a short the
        // stopless row fails too, and stays wanted.
        assert_eq!(
            (stats.failed, stats.placed),
            if short { (2, 0) } else { (1, 1) },
            "short={short} owner_first={owner_first} {stats:?}"
        );
        assert_eq!(s.count("by_id:"), 1, "looked up once: {:?}", s.log());
        if short {
            assert_eq!(protective_order_id(&pool, stopless).await, None);
        }
    }
}

/// A LONG's new fill is not held back by the other rows' lookups (`F-20`).
/// Twenty older entries each own a live stop that has fallen off the page;
/// the newest fill has none. A long's arm is capped by `qty_available` (the
/// resting sells reserve their shares), so the newest row decides on the
/// first read and arms at once -- as before `F-20` -- rather than after
/// twenty paced lookups: its stop rests before a Close contending 1s in even
/// asks for the lock. Resolving them first spread the pass over several
/// epochs, and that Close ended the group before the new fill was ever
/// protected.
#[tokio::test]
#[ignore]
async fn a_long_s_new_fill_arms_on_the_first_read_beside_older_off_page_stops() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    s.book.lock().unwrap().delay = Duration::from_millis(150);
    for i in 0..20 {
        let coid = format!("capy-{i:02}");
        entry(&pool, &coid, "BTC-USD.X", "buy", "0.01").await;
        let id = format!("stop-{i}");
        protect::db::record_placed(&pool, &coid, &id).await.unwrap();
        live_stop(&s.book, &id, &coid, "BTC/USD", "0.01");
        s.book.lock().unwrap().unlisted.push(id);
    }
    entry(&pool, "capy-20", "BTC-USD.X", "buy", "0.01").await;
    position(&s.book, "BTCUSD", "0.21", "0.01");

    let sweep = {
        let deps = s.deps.clone();
        tokio::spawn(async move { protect::sweep_unprotected(&deps).await })
    };
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let got = contend(
        pool.clone(),
        s.book.clone(),
        Duration::from_secs(3),
        Duration::from_millis(1000),
    )
    .await
    .unwrap();
    let stats = sweep.await.unwrap();

    let log = s.log();
    assert_eq!(
        log.get(..3),
        Some(
            &[
                "orders:BTC/USD".to_string(),
                "position:BTCUSD".to_string(),
                "place:capy-20-prot-0".to_string(),
            ][..]
        ),
        "the new fill arms on the first read: {stats:?} {log:?}"
    );
    assert_eq!(
        placements(&s)
            .into_iter()
            .map(|p| (p.0, p.1, p.2))
            .collect::<Vec<_>>(),
        vec![("capy-20-prot-0".into(), "sell".into(), "0.01".into())],
        "{log:?}"
    );
    let (asked, _) = got.expect("the contender never got the lock");
    let placed_at = s.book.lock().unwrap().placed_at[0];
    assert!(
        placed_at < asked,
        "placed {:?} after the Close asked for the lock",
        placed_at - asked
    );
    assert_eq!(s.count("OVERLAP"), 0, "{log:?}");
}

/// A fully covered group whose own by-id lookups spend the epoch budget costs
/// what it did when a row's lookup ran inside its decision (`F-20`). Four
/// rows, long and short, each owning a live stop that has fallen off the page;
/// each paced call takes 300ms against the 500ms budget. A row's own lookup is
/// a step under the budget, but its DECISION, once that lookup finds the stop
/// live, makes no broker call, so the epoch is not ended in between: two rows
/// per epoch, 2 read pairs + 4 lookups, that same count. Checking the budget
/// before such a decision too ended an epoch after every second lookup and
/// paid a third read pair.
#[tokio::test]
#[ignore]
async fn a_covered_group_s_lookups_cost_no_extra_read_pair() {
    for short in [false, true] {
        let pool = pool().await;
        let s = stub(pool.clone()).await;
        s.book.lock().unwrap().delay = Duration::from_millis(300);
        let (side, stop_side) = if short {
            ("sell", "buy")
        } else {
            ("buy", "sell")
        };
        for i in 0..4 {
            let coid = format!("capy-{i:02}");
            entry(&pool, &coid, "AAPL.US", side, "1").await;
            let id = format!("stop-{i}");
            protect::db::record_placed(&pool, &coid, &id).await.unwrap();
            side_stop(&s.book, &id, &coid, "AAPL", stop_side, "1");
            s.book.lock().unwrap().unlisted.push(id);
        }
        if short {
            position(&s.book, "AAPL", "-4", "-4");
        } else {
            position(&s.book, "AAPL", "4", "0");
        }

        let stats = protect::sweep_unprotected(&s.deps).await;

        assert_eq!(stats.broker_holds, 4, "short={short} {stats:?}");
        assert_eq!(
            (
                s.count("orders:"),
                s.count("position:"),
                s.count("by_id:"),
                s.log().len()
            ),
            (2, 2, 4, 8),
            "short={short}: {:?}",
            s.log()
        );
    }
}

/// The same group, but the LAST row's own lookup fails (`F-20` review): its
/// decision is a call-free failure, so like a row whose own stop rests it is
/// decided without the budget check. Checked first, the spent budget would
/// start a third read pair only to fail the row.
#[tokio::test]
#[ignore]
async fn a_failed_own_lookup_costs_no_extra_read_pair() {
    for short in [false, true] {
        let pool = pool().await;
        let s = stub(pool.clone()).await;
        s.book.lock().unwrap().delay = Duration::from_millis(300);
        let (side, stop_side) = if short {
            ("sell", "buy")
        } else {
            ("buy", "sell")
        };
        for i in 0..4 {
            let coid = format!("capy-{i:02}");
            entry(&pool, &coid, "AAPL.US", side, "1").await;
            let id = format!("stop-{i}");
            protect::db::record_placed(&pool, &coid, &id).await.unwrap();
            side_stop(&s.book, &id, &coid, "AAPL", stop_side, "1");
            s.book.lock().unwrap().unlisted.push(id);
        }
        // Processing order: capy-03 (newest), then capy-00, -01, -02.
        s.book.lock().unwrap().fail_by_id.push("stop-2".to_string());
        if short {
            position(&s.book, "AAPL", "-4", "-4");
        } else {
            position(&s.book, "AAPL", "4", "0");
        }

        let stats = protect::sweep_unprotected(&s.deps).await;

        assert_eq!(
            (stats.broker_holds, stats.failed),
            (3, 1),
            "short={short} {stats:?}"
        );
        assert!(placements(&s).is_empty(), "short={short} {:?}", s.log());
        assert_eq!(
            (
                s.count("orders:"),
                s.count("position:"),
                s.count("by_id:"),
                s.log().len()
            ),
            (2, 2, 4, 8),
            "short={short}: {:?}",
            s.log()
        );
    }
}

/// A recorded stop LISTED live on the first epoch's page, whose owner row is
/// decided in that epoch, falls off the page before the next one (newer
/// orders on a busy symbol push it past the newest 500). A SHORT of 2 from
/// three 1-share sells (one bought back by hand): the newest row owns that
/// stop, the oldest owns one off the page from the start, whose lookup spends
/// the first epoch, and the middle row has none and is judged on a re-read
/// that lists neither. It counts both only because every new epoch carries in
/// what earlier pages listed live (`F-20`), with no paced call; judged on the
/// re-read it armed a third buy stop on a 2-share short. The control: the
/// stop stays on the page, the short is 3, and the middle row arms exactly
/// its 1 -- the stop both listed and carried is counted once.
#[tokio::test]
#[ignore]
async fn a_short_does_not_over_arm_after_a_listed_stop_falls_off_the_page() {
    for (falls_off, short_qty, armed) in [(true, "-2", None), (false, "-3", Some("1"))] {
        let pool = pool().await;
        let s = stub(pool.clone()).await;
        s.book.lock().unwrap().delay =
            Duration::from_millis(protect::DEFAULT_SWEEP_LOCK_EPOCH_MS + 100);
        // Processing order (#162): capy-3 (newest), then capy-1, capy-2.
        for coid in ["capy-1", "capy-2", "capy-3"] {
            entry(&pool, coid, "AAPL.US", "sell", "1").await;
        }
        protect::db::record_placed(&pool, "capy-3", "stop-a")
            .await
            .unwrap();
        side_stop(&s.book, "stop-a", "capy-3", "AAPL", "buy", "1");
        if falls_off {
            s.book
                .lock()
                .unwrap()
                .unlist_after_first_read
                .push("stop-a".to_string());
        }
        protect::db::record_placed(&pool, "capy-1", "stop-c")
            .await
            .unwrap();
        side_stop(&s.book, "stop-c", "capy-1", "AAPL", "buy", "1");
        s.book.lock().unwrap().unlisted.push("stop-c".to_string());
        position(&s.book, "AAPL", short_qty, short_qty);

        let stats = protect::sweep_unprotected(&s.deps).await;

        assert_eq!(
            placements(&s)
                .into_iter()
                .map(|p| (p.0, p.1, p.2))
                .collect::<Vec<_>>(),
            armed
                .map(|q| (
                    "capy-2-prot-0".to_string(),
                    "buy".to_string(),
                    q.to_string()
                ))
                .into_iter()
                .collect::<Vec<_>>(),
            "falls_off={falls_off} {stats:?} {:?}",
            s.log()
        );
        assert_eq!(
            s.log().get(..2),
            Some(&["orders:AAPL".to_string(), "position:AAPL".to_string()][..])
        );
        assert_eq!(
            s.count("orders:"),
            2,
            "the middle row is judged on a re-read: {:?}",
            s.log()
        );
        assert_eq!(
            s.count("by_id:"),
            1,
            "the carried stop costs no lookup: {:?}",
            s.log()
        );
    }
}

/// A stop placed beside a resting bracket BUY can meet Alpaca's wash-trade
/// refusal (`403 40310000`, measured 2026-08-04 against an opposite-side
/// resting order). The balance is still free, so it is a loud `Failed` --
/// never `Blocked`, which would read as a non-event.
#[tokio::test]
#[ignore]
async fn a_wash_trade_refusal_beside_a_resting_bracket_is_a_failure() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-x", "AAPL.US", "buy", "2").await;
    protect::db::record_placed(&pool, "capy-x", "x-stop")
        .await
        .unwrap();
    dead_stop(&s.book, "x-stop", "capy-x", "sell", "2");
    captured_bracket(
        &s.book,
        AAPL_GROUP,
        "AAPL",
        ("new", "2", "0"),
        "held",
        "held",
        false,
    );
    position(&s.book, "AAPL", "2", "2");
    s.book.lock().unwrap().place_403_wash_trade = true;

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!(s.count("place:capy-x-prot-1"), 1, "{:?}", s.log());
    assert_eq!((stats.failed, stats.blocked), (1, 0), "{stats:?}");
    assert_eq!(
        protective_order_id(&pool, "capy-x").await,
        None,
        "the row stays flagged so the next sweep retries"
    );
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
        /// Retirements make this bite, and since #162 so do several placements
        /// in one group: the newest filled row arms, then each superseded row
        /// covers what is left, every one on a fresh read.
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

        /// #162. Whatever fills, own stops (none, live, dead) and position size
        /// a group holds, long or SHORT: once the sweep settles,
        /// * it has never added stop quantity past the position -- the placed
        ///   total is at most what the pre-existing live stops left uncovered;
        /// * it covers the position wherever its rows can: live stop quantity
        ///   reaches `min(needed, pre-existing + every stopless row's fill)`,
        ///   `needed` being the position less the coverage tolerance.
        ///
        /// A SHORT is where the cap is the only guard: a buy stop reserves no
        /// shares, so its `qty_available` stays the whole position.
        ///
        /// `F-20`: optionally a captured bracket entry on the same side rests
        /// (`new`) or has partly filled, its legs dormant, the position holding
        /// its fill F, and (long) its held legs reserving the balance or not.
        /// Its leg activates for the parent's quantity Q when it completes,
        /// when the position grows by Q - F, so the sweep must leave F to it:
        /// `active after the sweep + Q <= |pos| + (Q - F)`, i.e. the placed
        /// total stays within what the pre-existing stops AND the pending fill
        /// leave uncovered. Coverage still reaches what rows can, short of F.
        #[test]
        #[ignore]
        fn stops_never_exceed_the_position_and_cover_it_where_rows_can(
            fills in proptest::collection::vec((1u32..=4, 0u8..3, 1u32..=4), 1..6),
            long in any::<bool>(),
            position_pick in 0u32..100,
            // Appended last, so the saved seeds draw the cases above unchanged.
            bracket in proptest::option::of((1u32..=4, 0u32..4, any::<bool>())),
        ) {
            let rt = tokio::runtime::Runtime::new().unwrap();
            let (covered_before, stopless_fill, position_mag, available, pending, placed_total) = rt.block_on(async {
                let pool = pool().await;
                let s = stub(pool.clone()).await;
                let (side, stop_side) = if long { ("buy", "sell") } else { ("sell", "buy") };
                let mut covered_before = Decimal::ZERO;
                let mut stopless_fill = Decimal::ZERO;
                let mut total_fill = Decimal::ZERO;
                for (i, (fill, recorded, stop_qty)) in fills.iter().enumerate() {
                    let coid = format!("capy-q{i}");
                    let fill = Decimal::from(*fill);
                    total_fill += fill;
                    entry(&pool, &coid, "AAPL.US", side, &fill.to_string()).await;
                    match recorded {
                        // A live own stop, sized at most to its own fill.
                        1 => {
                            let qty = Decimal::from(*stop_qty).min(fill);
                            covered_before += qty;
                            let id = format!("stop-{i}");
                            protect::db::record_placed(&pool, &coid, &id).await.unwrap();
                            side_stop(&s.book, &id, &coid, "AAPL", stop_side, &qty.to_string());
                        }
                        // Recorded, but gone at the broker.
                        2 => {
                            stopless_fill += fill;
                            protect::db::record_placed(&pool, &coid, &format!("gone-{i}"))
                                .await
                                .unwrap();
                        }
                        _ => stopless_fill += fill,
                    }
                }
                // A still-filling bracket entry: Q ordered, F < Q filled.
                let (dormant_qty, pending, legs_reserve) = match bracket {
                    Some((q, f, reserve)) => {
                        let f = f.min(q - 1);
                        let status = if f > 0 { "partially_filled" } else { "new" };
                        captured_bracket(
                            &s.book,
                            TQQQ_GROUP,
                            "AAPL",
                            (status, &q.to_string(), &f.to_string()),
                            "held",
                            "held",
                            !long,
                        );
                        (Decimal::from(q), Decimal::from(f), reserve)
                    }
                    None => (Decimal::ZERO, Decimal::ZERO, false),
                };
                // Anywhere from one share to the rows' whole fill (plus the
                // bracket's): a position can be smaller than its rows (reduced
                // by something else).
                let position_mag = Decimal::from(
                    1 + position_pick % (total_fill + pending).try_into().unwrap_or(1u32),
                );
                let reserved = if legs_reserve { dormant_qty } else { Decimal::ZERO };
                let (qty, avail) = if long {
                    (position_mag, (position_mag - covered_before - reserved).max(Decimal::ZERO))
                } else {
                    (-position_mag, -position_mag)
                };
                position(&s.book, "AAPL", &qty.to_string(), &avail.to_string());
                for _ in 0..4 {
                    protect::sweep_unprotected(&s.deps).await;
                }
                let placed_total: Decimal = placements(&s)
                    .iter()
                    .map(|p| p.2.parse::<Decimal>().unwrap())
                    .sum();
                (covered_before, stopless_fill, position_mag, avail.abs(), pending, placed_total)
            });

            let room = (position_mag - covered_before - pending).max(Decimal::ZERO);
            prop_assert!(
                placed_total <= room,
                "placed {placed_total} past the {room} left uncovered (position {position_mag}, pre-existing {covered_before}, pending fill {pending})"
            );
            let needed = position_mag * Decimal::from(99) / Decimal::ONE_HUNDRED;
            let floor = needed
                .min(position_mag - pending)
                .min(covered_before + stopless_fill)
                .min(covered_before + available);
            prop_assert!(
                covered_before + placed_total >= floor,
                "covered {} below {floor} (position {position_mag}, pre-existing {covered_before}, stopless fills {stopless_fill}, available {available}, pending fill {pending})",
                covered_before + placed_total
            );
        }
    }
}

/// #168. A placement the broker refuses because the balance is committed
/// elsewhere is NOT an unprotected position, and must not be reported as one.
///
/// This is the 2026-09-16 08:01 ET sequence, reproduced: the sweep reads a
/// position with balance available, decides to arm it, and by the time the
/// order reaches Alpaca a close's market sell has reserved everything --
/// `403 40310000 insufficient balance`. The run's only alarm-level line was
/// this, over a position that was deliberately being closed.
///
/// The row still wants a stop and the next sweep still retries it. The only
/// thing that changes is what it is CALLED, and `failed` keeps meaning
/// "genuinely could not protect".
#[tokio::test]
#[ignore]
async fn a_balance_committed_elsewhere_is_blocked_not_a_failure() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-blocked-1", "BTC-USD.X", "buy", "0.01").await;
    // Available when the epoch reads it, so the sweep genuinely decides to arm.
    position(&s.book, "BTCUSD", "0.01", "0.01");
    s.book.lock().unwrap().place_403_insufficient_balance = true;

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!(stats.blocked, 1, "{stats:?}");
    assert_eq!(
        stats.failed, 0,
        "a reserved balance is not an unprotected position: {stats:?}"
    );
    assert_eq!(
        protective_order_id(&pool, "capy-blocked-1").await,
        None,
        "the row must stay flagged so the next sweep retries"
    );
}

/// The same refusal, but the position really is sitting there unreserved: the
/// broker said no for some other reason. That IS a failure, and must keep
/// alarming. Without this, the #168 fix would be indistinguishable from
/// swallowing every placement error.
#[tokio::test]
#[ignore]
async fn a_refusal_with_the_balance_still_free_is_a_failure() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    entry(&pool, "capy-failed-1", "BTC-USD.X", "buy", "0.01").await;
    position(&s.book, "BTCUSD", "0.01", "0.01");
    // `fail_places` without the reservation: the refusal stands, the balance
    // does not move, so re-asking the broker finds nothing holding it.
    s.book.lock().unwrap().fail_places_leaving_balance = true;

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!(stats.failed, 1, "{stats:?}");
    assert_eq!(stats.blocked, 0, "{stats:?}");
}

/// `F-20` review: a newer read wins for every order it lists, in any status.
/// A stop listed live on the first read, canceled after it, listed canceled on
/// the second and missing from the third (newer orders pushed it off) must not
/// be carried back as live. Short 3 from four 1-share sells; capy-4 owns
/// stop-x (that one), capy-1 owns stop-y (live, never listed). Each call ends
/// a read epoch. Only stop-y covers, so the two stopless rows arm 1 each.
/// Carried stale, stop-x would count and capy-3 would arm nothing.
#[tokio::test]
#[ignore]
async fn a_stop_a_later_read_lists_dead_is_not_carried_back_as_live() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    s.book.lock().unwrap().delay =
        Duration::from_millis(protect::DEFAULT_SWEEP_LOCK_EPOCH_MS + 100);
    // Order: capy-4 (newest), capy-1, capy-2, capy-3.
    for coid in ["capy-1", "capy-2", "capy-3", "capy-4"] {
        entry(&pool, coid, "AAPL.US", "sell", "1").await;
    }
    protect::db::record_placed(&pool, "capy-4", "stop-x")
        .await
        .unwrap();
    side_stop(&s.book, "stop-x", "capy-4", "AAPL", "buy", "1");
    protect::db::record_placed(&pool, "capy-1", "stop-y")
        .await
        .unwrap();
    side_stop(&s.book, "stop-y", "capy-1", "AAPL", "buy", "1");
    {
        let mut b = s.book.lock().unwrap();
        b.listing_by_read
            .insert("stop-x".into(), vec![true, true, false]);
        b.status_after_read.push(("stop-x".into(), 0, "canceled"));
        b.unlisted.push("stop-y".into());
    }
    position(&s.book, "AAPL", "-3", "-3");

    let stats = protect::sweep_unprotected(&s.deps).await;

    assert_eq!(
        placements(&s)
            .into_iter()
            .map(|p| (p.0, p.2))
            .collect::<Vec<_>>(),
        vec![
            ("capy-2-prot-0".to_string(), "1".to_string()),
            ("capy-3-prot-0".to_string(), "1".to_string())
        ],
        "{stats:?} {:?}",
        s.log()
    );
}

/// The same for a stop found live BY ID: off the first read, found live by
/// id, canceled right after, listed canceled on the second read and missing
/// from the third. It must not be carried back as live either.
#[tokio::test]
#[ignore]
async fn a_stop_found_by_id_then_listed_dead_is_not_carried_back_as_live() {
    let pool = pool().await;
    let s = stub(pool.clone()).await;
    s.book.lock().unwrap().delay =
        Duration::from_millis(protect::DEFAULT_SWEEP_LOCK_EPOCH_MS + 100);
    for coid in ["capy-1", "capy-2", "capy-3", "capy-4"] {
        entry(&pool, coid, "AAPL.US", "sell", "1").await;
    }
    protect::db::record_placed(&pool, "capy-4", "stop-x")
        .await
        .unwrap();
    side_stop(&s.book, "stop-x", "capy-4", "AAPL", "buy", "1");
    protect::db::record_placed(&pool, "capy-1", "stop-y")
        .await
        .unwrap();
    side_stop(&s.book, "stop-y", "capy-1", "AAPL", "buy", "1");
    {
        let mut b = s.book.lock().unwrap();
        b.listing_by_read
            .insert("stop-x".into(), vec![false, true, false]);
        b.status_after_by_id.push(("stop-x".into(), "canceled"));
        b.unlisted.push("stop-y".into());
    }
    position(&s.book, "AAPL", "-3", "-3");

    let stats = protect::sweep_unprotected(&s.deps).await;

    let placed: Vec<(String, String)> = placements(&s).into_iter().map(|p| (p.0, p.2)).collect();
    let total: Decimal = placed.iter().map(|p| p.1.parse::<Decimal>().unwrap()).sum();
    // stop-y covers 1 of 3: whatever rows arm, they arm the 2 left, no less.
    assert_eq!(
        total,
        Decimal::from(2),
        "{placed:?} {stats:?} {:?}",
        s.log()
    );
}
