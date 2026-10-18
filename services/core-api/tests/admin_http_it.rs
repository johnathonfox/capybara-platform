//! Postgres-gated tests of who may reach the `/admin/*` routes, driven through
//! the real `admin::router` against a stub broker. Run with a throwaway
//! postgres:16 and
//! `SUBMIT_TEST_URL=postgres://trading:trading@localhost:55432/trading \
//!    cargo test -p core-api --test admin_http_it -- --ignored --test-threads=1`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::delete;
use axum::{Json, Router};
use core_api::admin::{panic_guard::PanicGuard, router, AdminState};
use core_api::auth::session::{AuthedUser, ROLE_ADMIN, ROLE_SERVICE};
use core_api::risk::asset::AssetCache;
use core_api::risk::context::RiskLimits;
use core_api::risk::gap_stats::GapStatsCache;
use core_api::submit::alpaca::TradingClient;
use core_api::submit::SubmitState;
use rust_decimal::Decimal;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("SUBMIT_TEST_URL").expect("SUBMIT_TEST_URL");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

/// A stub Alpaca whose account-wide `DELETE /v2/orders` counts its calls and
/// cancels nothing. Nothing here can reach a real broker.
async fn spawn_cancel_all_stub(hits: Arc<AtomicUsize>) -> String {
    let app = Router::new().route(
        "/v2/orders",
        delete(move || {
            let hits = hits.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                Json(json!([]))
            }
        }),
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

fn admin_state(pool: sqlx::PgPool, base: String) -> AdminState {
    AdminState {
        submit: SubmitState {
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
            // `connect` only builds a client config; nothing here emits.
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
            marketdata_pool: None,
            overnight_gap_kill_pct: Decimal::from(5),
            open_orders: Arc::new(core_api::submit::open_orders_cache::OpenOrdersCache::new(
                Duration::from_secs(60),
            )),
        },
        panic_guard: Arc::new(PanicGuard::new(60_000_000_000)),
    }
}

async fn post_as(state: AdminState, uri: &str, role: &str) -> StatusCode {
    let mut req = Request::post(uri)
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    req.extensions_mut().insert(AuthedUser {
        username: format!("it-{role}"),
        role: role.to_string(),
        csrf_token: String::new(),
    });
    router(state).oneshot(req).await.unwrap().status()
}

/// #98. `mcp-server` reaches core-api with `BOT_SERVICE_TOKEN`, which
/// `require_auth` admits as role `service`, and its `cancel_all_orders` tool
/// posts to this route. `require_admin` refused that role, so with
/// `MCP_ACTIONS_ENABLED=true` the tool was advertised and could only ever
/// answer `forbidden`. The service principal must reach the broker call.
#[tokio::test]
#[ignore]
async fn the_service_principal_can_cancel_all_orders() {
    let hits = Arc::new(AtomicUsize::new(0));
    let base = spawn_cancel_all_stub(hits.clone()).await;
    let state = admin_state(pool().await, base);

    assert_eq!(
        post_as(state, "/admin/orders/cancel-all", ROLE_SERVICE).await,
        StatusCode::OK
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1, "the broker cancel ran");
}

/// #98, the other MCP emergency tool. The flatten itself enumerates the
/// ledger, so this asserts the guard only: past it the handler answers 200
/// with a summary whatever the book holds.
#[tokio::test]
#[ignore]
async fn the_service_principal_can_flatten_all_positions() {
    let hits = Arc::new(AtomicUsize::new(0));
    let base = spawn_cancel_all_stub(hits).await;
    let state = admin_state(pool().await, base);

    assert_eq!(
        post_as(state, "/admin/positions/flatten-all", ROLE_SERVICE).await,
        StatusCode::OK
    );
}

/// What #98 must NOT widen. `/admin/panic` is not an MCP tool and stays
/// admin-only, and a non-admin human is still refused everywhere.
#[tokio::test]
#[ignore]
async fn panic_stays_admin_only_and_a_non_admin_human_is_still_refused() {
    let hits = Arc::new(AtomicUsize::new(0));
    let base = spawn_cancel_all_stub(hits.clone()).await;
    let pool = pool().await;

    assert_eq!(
        post_as(
            admin_state(pool.clone(), base.clone()),
            "/admin/panic",
            ROLE_SERVICE
        )
        .await,
        StatusCode::FORBIDDEN
    );
    for uri in [
        "/admin/orders/cancel-all",
        "/admin/positions/flatten-all",
        "/admin/panic",
    ] {
        assert_eq!(
            post_as(admin_state(pool.clone(), base.clone()), uri, "trader").await,
            StatusCode::FORBIDDEN,
            "{uri}"
        );
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "no refused call reached the broker"
    );

    // And the admin still gets through.
    assert_eq!(
        post_as(
            admin_state(pool, base),
            "/admin/orders/cancel-all",
            ROLE_ADMIN
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

// --- #98 review: the emergency sweeps must not overlap ---

/// A stub broker whose position read BLOCKS until released, so a flatten-all
/// is held mid-sweep for as long as the test wants. The read answers 404 (no
/// position), so no order is ever submitted even after release.
#[derive(Default)]
struct HeldBroker {
    position_reads: AtomicUsize,
    cancels: AtomicUsize,
    released: std::sync::atomic::AtomicBool,
    release: tokio::sync::Notify,
}

impl HeldBroker {
    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
        self.release.notify_waiters();
    }

    async fn wait_for_reads(&self, n: usize) {
        for _ in 0..500 {
            if self.position_reads.load(Ordering::SeqCst) >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the sweep never reached the broker's position read");
    }
}

async fn spawn_held_broker(b: Arc<HeldBroker>) -> String {
    use axum::routing::get;
    let reads = b.clone();
    let cancels = b.clone();
    let app = Router::new()
        .route(
            "/v2/positions/{symbol}",
            get(move || {
                let b = reads.clone();
                async move {
                    b.position_reads.fetch_add(1, Ordering::SeqCst);
                    loop {
                        let notified = b.release.notified();
                        tokio::pin!(notified);
                        notified.as_mut().enable();
                        if b.released.load(Ordering::SeqCst) {
                            break;
                        }
                        notified.await;
                    }
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({"message": "position does not exist"})),
                    )
                }
            }),
        )
        .route(
            "/v2/orders",
            delete(move || {
                let b = cancels.clone();
                async move {
                    b.cancels.fetch_add(1, Ordering::SeqCst);
                    Json(json!([]))
                }
            }),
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

/// A one-share AAPL short in the ledger, so flatten-all has an instrument to
/// sweep. Returns the row's id so the test can remove exactly that row.
async fn seed_short(pool: &sqlx::PgPool) -> String {
    let order_id = format!(
        "it-i98-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    sqlx::query(
        "INSERT INTO oms_orders
            (order_id, broker_order_id, instrument_id, side, status, origin,
             qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns)
         VALUES ($1, 'b-i98', 'AAPL.US', 2, 4, 1, 1, 1, 200, NULL, '', 42)",
    )
    .bind(&order_id)
    .execute(pool)
    .await
    .unwrap();
    order_id
}

async fn unseed(pool: &sqlx::PgPool, order_id: &str) {
    sqlx::query("DELETE FROM oms_orders WHERE order_id = $1")
        .bind(order_id)
        .execute(pool)
        .await
        .unwrap();
}

/// The B4-C1 class, reached by overlap. Two flatten-alls both read the same
/// ledger (it does not move until a cover FILLS) and each re-reads the broker
/// independently, so both can size and submit a cover before either lands --
/// covering a short twice and leaving it long and unprotected. Each call mints
/// a fresh client_order_id, so the broker cannot dedupe them either. While one
/// emergency sweep is running, every other one -- flatten-all, cancel-all, or
/// panic -- is refused with 409 and reaches no broker.
#[tokio::test]
#[ignore]
async fn a_second_emergency_sweep_while_one_is_running_is_refused_and_does_nothing() {
    let pool = pool().await;
    let seeded = seed_short(&pool).await;
    let broker = Arc::new(HeldBroker::default());
    let state = admin_state(pool.clone(), spawn_held_broker(broker.clone()).await);

    let first = tokio::spawn({
        let state = state.clone();
        async move { post_as(state, "/admin/positions/flatten-all", ROLE_SERVICE).await }
    });
    broker.wait_for_reads(1).await;

    for (uri, role) in [
        ("/admin/positions/flatten-all", ROLE_SERVICE),
        ("/admin/orders/cancel-all", ROLE_SERVICE),
        ("/admin/panic", ROLE_ADMIN),
    ] {
        assert_eq!(
            post_as(state.clone(), uri, role).await,
            StatusCode::CONFLICT,
            "{uri} must be refused while a flatten-all is in flight"
        );
    }
    assert_eq!(broker.position_reads.load(Ordering::SeqCst), 1);
    assert_eq!(broker.cancels.load(Ordering::SeqCst), 0);

    broker.release();
    assert_eq!(first.await.unwrap(), StatusCode::OK);
    // Released: the next sweep is admitted.
    assert_eq!(
        post_as(state, "/admin/orders/cancel-all", ROLE_SERVICE).await,
        StatusCode::OK
    );
    assert_eq!(broker.cancels.load(Ordering::SeqCst), 1);

    unseed(&pool, &seeded).await;
}

/// The MCP case specifically: an automated caller times out and retries. The
/// dropped request must neither abort the sweep nor release the guard, or the
/// retry is exactly the overlapping second sweep above.
#[tokio::test]
#[ignore]
async fn a_timed_out_flatten_keeps_running_and_its_retry_is_refused() {
    let pool = pool().await;
    let seeded = seed_short(&pool).await;
    let broker = Arc::new(HeldBroker::default());
    let state = admin_state(pool.clone(), spawn_held_broker(broker.clone()).await);

    let timed_out = tokio::time::timeout(
        Duration::from_millis(300),
        post_as(state.clone(), "/admin/positions/flatten-all", ROLE_SERVICE),
    )
    .await;
    assert!(
        timed_out.is_err(),
        "the held broker should outlast the client"
    );
    broker.wait_for_reads(1).await;

    assert_eq!(
        post_as(state.clone(), "/admin/positions/flatten-all", ROLE_SERVICE).await,
        StatusCode::CONFLICT
    );
    assert_eq!(broker.position_reads.load(Ordering::SeqCst), 1);

    broker.release();
    // The detached sweep finishes on its own and frees the guard.
    let mut admitted = false;
    for _ in 0..200 {
        if post_as(state.clone(), "/admin/orders/cancel-all", ROLE_SERVICE).await == StatusCode::OK
        {
            admitted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(admitted, "the guard must free once the detached sweep ends");

    unseed(&pool, &seeded).await;
}

/// #79 on flatten-all, which MCP can now call. The protection sweep and Close
/// both take the per-instrument lock across their position read and order;
/// panic takes it around its cancel-and-close. Standalone flatten-all did not,
/// so it could read the position while a protective stop was being placed and
/// size a close against a balance that stop was about to reserve -- or rest a
/// stop on a flat account once the close fills. It must wait for the lock like
/// panic does (bounded: it proceeds without it after the panic wait).
#[tokio::test]
#[ignore]
async fn flatten_all_waits_for_the_instrument_lock_before_reading_the_broker() {
    let pool = pool().await;
    let seeded = seed_short(&pool).await;
    let broker = Arc::new(HeldBroker::default());
    broker.release(); // position reads answer immediately
    let state = admin_state(pool.clone(), spawn_held_broker(broker.clone()).await);

    // Stand in for a protective placement in progress on AAPL.US.
    let placement =
        core_api::submit::protect::db::lock_instrument(&pool, "AAPL.US", Duration::from_secs(5))
            .await
            .unwrap()
            .expect("the test takes the instrument lock");

    let flatten = tokio::spawn({
        let state = state.clone();
        async move { post_as(state, "/admin/positions/flatten-all", ROLE_SERVICE).await }
    });
    // Well inside panic's default 3s lock wait.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert_eq!(
        broker.position_reads.load(Ordering::SeqCst),
        0,
        "flatten-all read the broker while a placement held the instrument lock"
    );

    drop(placement);
    broker.wait_for_reads(1).await;
    assert_eq!(flatten.await.unwrap(), StatusCode::OK);

    unseed(&pool, &seeded).await;
}
