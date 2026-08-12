//! Modular monolith: OMS (B), risk engine (C), submission arm (D),
//! reconciliation (E), auth (F). The ONLY path to the broker; one shared
//! client-side `RateGate` paces every outbound broker call. Phase 2.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use core_api::admin;
use core_api::auth::config::AuthConfig;
use core_api::auth::http::{self as auth_http, AuthState};
use core_api::auth::ratelimit::RateLimiter;
use core_api::auth::session::AuthMwState;
use core_api::oms;
use core_api::reconcile::config::ReconcileConfig;
use core_api::reconcile::sweep::{self, ReconcileDeps};
use core_api::risk::context::RiskLimits;
use core_api::submit::{self, alpaca::TradingClient, config::SubmitConfig, SubmitState};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let brokers = common::config::env_or("KAFKA_BROKERS", "localhost:9092");

    let pg = oms::db::PgConfig::from_env();
    // Retried rather than attempted once (O-3). Which routers this process
    // mounts is decided here and never revisited, so losing a boot race costs
    // the whole process: on a node reboot this ran before CoreDNS was serving,
    // failed with "Temporary failure in name resolution", and core-api then
    // served no `/auth/*` at all while reporting 1/1 Running. Login answered
    // "Invalid username, password, or code", because the route was absent and a
    // 404 is indistinguishable from a rejection — the least useful place for
    // this failure to surface.
    //
    // Only the CONNECT is retried. A migration failure means Postgres answered
    // and the schema is wrong, which waiting does not repair; it stays a
    // one-shot error exactly as before.
    let pool = match common::startup::connect_with_retry("postgres", || oms::db::connect(&pg)).await
    {
        Some(pool) => match oms::db::run_migrations(&pool).await {
            Ok(()) => Some(pool),
            Err(err) => {
                tracing::error!(error = %err, "migrations failed; OMS + submission + reconcile + auth disabled");
                None
            }
        },
        None => None,
    };
    if pool.is_none() {
        common::startup::warn_degraded_forever(
            "core-api",
            "no database: /auth/* and the order path are not mounted",
        );
    }

    // The R-BL9 fill trigger, handed to the OMS loop once the broker client
    // exists. Stays `None` when there is no submission arm and no reconcile, so
    // the OMS loop is broker-free exactly as it was before R-BL9.
    let mut protect_deps: Option<core_api::submit::protect::ProtectDeps> = None;

    let submit_cfg = SubmitConfig::from_env()?;
    let reconcile_cfg = ReconcileConfig::from_env()?;

    // Tracks the real routing outcome so `GET /capabilities` cannot claim the
    // submission arm is armed when the router that carries it is empty.
    let mut submit_enabled = false;

    // Build the submit (D) router as a value; empty when disabled or no DB.
    let submit_router = match pool.clone() {
        Some(pool) if submit_cfg.is_some() || reconcile_cfg.is_some() => {
            let registry = Arc::new(contracts::registry::Registry::load_default()?);
            let producer = Arc::new(bus::Producer::connect(&brokers)?);
            let client = build_client(&submit_cfg);

            protect_deps = Some(core_api::submit::protect::ProtectDeps {
                pool: pool.clone(),
                client: client.clone(),
                registry: registry.clone(),
            });

            if let Some(rc) = reconcile_cfg {
                let deps = ReconcileDeps {
                    pool: pool.clone(),
                    client: client.clone(),
                    producer: producer.clone(),
                    registry: registry.clone(),
                    lookback: rc.lookback,
                    pending_grace_ns: rc.pending_grace_ns,
                };
                let interval = rc.interval;
                tracing::info!("reconciliation ENABLED");
                tokio::spawn(async move { sweep::run(deps, interval).await });
            } else {
                tracing::info!("reconciliation disabled");
            }

            match submit_cfg {
                Some(cfg) => {
                    submit_enabled = true;
                    let state = SubmitState {
                        pool,
                        client,
                        producer,
                        registry,
                        limits: RiskLimits {
                            max_notional: cfg.max_notional,
                            max_qty: cfg.max_qty,
                        },
                        max_quote_age_ns: cfg.max_quote_age_ns,
                        shortability: Arc::new(
                            core_api::risk::shortability::ShortabilityCache::new(
                                cfg.shortability_ttl,
                            ),
                        ),
                        quote_cache: connect_quote_cache().await,
                    };
                    tracing::info!("submission arm ENABLED");
                    tracing::info!("emergency admin controls ENABLED");
                    let admin_state = admin::AdminState {
                        submit: state.clone(),
                        // One guard for the whole process: axum clones
                        // AdminState per request, and every clone must share
                        // the same in-flight state or the guard against a
                        // concurrent second sweep guards nothing.
                        panic_guard: Arc::new(admin::panic_guard::PanicGuard::new(
                            admin::panic_guard::PANIC_GUARD_TTL_NS,
                        )),
                    };
                    submit::router(state).merge(admin::router(admin_state))
                }
                None => {
                    tracing::info!("submission arm disabled");
                    Router::new()
                }
            }
        }
        _ => {
            tracing::info!("submission arm + reconciliation disabled");
            Router::new()
        }
    };

    // OMS consume loop (B). Spawned here rather than earlier so it can carry
    // the R-BL9 fill trigger: this loop is where a fill first becomes known,
    // and a filled bot entry needs its broker-held stop placed then — not one
    // reconcile interval later.
    if let Some(pool) = pool.clone() {
        let brokers = brokers.clone();
        tokio::spawn(async move {
            if let Err(err) = oms::consume::run(brokers, pool, protect_deps).await {
                tracing::error!(error = %err, "OMS consume loop exited");
            }
        });
    }

    // Strategy registry (M): `/strategies` routes, independent of the D
    // submission arm (no broker dependency) — enabled whenever the DB is up.
    let strategy_registry_router = match pool.clone() {
        Some(pool) => {
            let state = core_api::strategy_registry::StrategyRegistryState { pool };
            tracing::info!("strategy registry ENABLED");
            core_api::strategy_registry::router(state)
        }
        None => {
            tracing::info!("strategy registry disabled (no DB)");
            Router::new()
        }
    };
    // Leaderboard (composite ranking, Slice N): `GET /leaderboard`, pool-only
    // (no broker/registry dependency) — enabled whenever the DB is up, same
    // gating as the strategy registry above.
    let leaderboard_router = match pool.clone() {
        Some(pool) => {
            tracing::info!("leaderboard ENABLED");
            Router::new()
                .route(
                    "/leaderboard",
                    axum::routing::get(core_api::leaderboard::leaderboard),
                )
                .with_state(pool)
        }
        None => {
            tracing::info!("leaderboard disabled (no DB)");
            Router::new()
        }
    };
    // Capabilities: mounted independently of the submission arm, unlike
    // everything else that arm gates. A client has to be able to ask "is
    // trading disarmed on purpose?" precisely when the submission arm is
    // absent, and to see paper-vs-live regardless. It still lives on the
    // protected surface, so it is unavailable when auth is enabled and the
    // database is down.
    let capabilities_router =
        core_api::capabilities::router(core_api::capabilities::CapabilitiesState {
            submit_enabled,
            mode: core_api::capabilities::mode_for(&common::config::env_or(
                "ALPACA_TRADING_REST_URL",
                "https://paper-api.alpaca.markets",
            )),
        });

    let protected_extra = submit_router
        .merge(strategy_registry_router)
        .merge(leaderboard_router)
        .merge(capabilities_router);

    // Auth (F): wrap the protected surface (auth routes + D order routes) when
    // enabled and the DB is up. Disabled → today's behavior (submit router as-is).
    let auth_cfg = AuthConfig::from_env();
    let extra = match (auth_cfg.enabled, pool) {
        (true, Some(pool)) => {
            let limiter = Arc::new(Mutex::new(RateLimiter::new(
                auth_cfg.rate_max,
                auth_cfg.rate_window_ns,
            )));
            let auth_state = AuthState {
                pool: pool.clone(),
                limiter,
                cookie_secure: auth_cfg.cookie_secure,
                session_ttl_ns: auth_cfg.session_ttl_ns,
            };
            let mw_state = AuthMwState {
                pool,
                csrf_exempt_prefixes: Arc::new(auth_cfg.csrf_exempt_prefixes),
                bot_service_token: Arc::new(auth_cfg.bot_service_token.clone()),
            };
            tracing::info!("auth ENABLED");
            auth_http::build_router(auth_state, mw_state, protected_extra)
        }
        (true, None) => {
            tracing::warn!("auth enabled but no DB; auth + order routes unavailable (health only)");
            Router::new()
        }
        (false, _) => {
            tracing::warn!("auth DISABLED; order routes are unauthenticated");
            protected_extra
        }
    };

    common::run_service("core-api", extra).await
}

/// Build the shared broker client from Alpaca env. When the submission arm is
/// configured its parsed creds/bases/pacing are used; otherwise reconcile-only
/// mode reads the same env directly with matching defaults.
fn build_client(submit_cfg: &Option<SubmitConfig>) -> Arc<TradingClient> {
    match submit_cfg {
        Some(cfg) => Arc::new(TradingClient::new(
            cfg.trading_base.clone(),
            cfg.data_base.clone(),
            cfg.key.clone(),
            cfg.secret.clone(),
            cfg.min_interval,
            cfg.http_timeout,
            cfg.http_connect_timeout,
        )),
        None => Arc::new(TradingClient::new(
            common::config::env_or(
                "ALPACA_TRADING_REST_URL",
                "https://paper-api.alpaca.markets",
            ),
            common::config::env_or("ALPACA_DATA_REST_URL", "https://data.alpaca.markets"),
            std::env::var("ALPACA_KEY_ID").expect("ALPACA_KEY_ID not set (reconcile enabled)"),
            std::env::var("ALPACA_SECRET_KEY")
                .expect("ALPACA_SECRET_KEY not set (reconcile enabled)"),
            Duration::from_millis(common::config::env_parse("REST_MIN_INTERVAL_MS", 300u64)),
            Duration::from_secs(common::config::env_parse(
                "ALPACA_HTTP_TIMEOUT_SECS",
                submit::alpaca::DEFAULT_HTTP_TIMEOUT_SECS,
            )),
            Duration::from_secs(common::config::env_parse(
                "ALPACA_CONNECT_TIMEOUT_SECS",
                submit::alpaca::DEFAULT_CONNECT_TIMEOUT_SECS,
            )),
        )),
    }
}

/// Connect the read side of the gateway's streaming last-value quote cache.
///
/// Fails open, always. The cache is an *improvement* to the risk engine's quote
/// (see `submit::quote_cache`), never a prerequisite for trading: an
/// unreachable Redis here must leave the order path exactly as it was, running
/// on Alpaca's REST quote. Returning `None` on error rather than propagating it
/// is what keeps a cache outage from becoming a trading outage.
///
/// Logged either way. A silent `None` would restore the original defect —
/// crypto orders rejected `stale_quote` roughly one time in six — with nothing
/// in the logs to say the cache was never connected.
async fn connect_quote_cache() -> Option<redis::aio::MultiplexedConnection> {
    let url = common::config::env_or("REDIS_URL", "redis://localhost:6379");
    match redis::Client::open(url.clone()) {
        Ok(client) => match client.get_multiplexed_async_connection().await {
            Ok(conn) => {
                tracing::info!(url = %url, "quote cache connected; risk quotes use the fresher of cache/REST");
                Some(conn)
            }
            Err(e) => {
                tracing::warn!(error = %e, url = %url, "quote cache unreachable; risk quotes fall back to Alpaca REST only");
                None
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, url = %url, "quote cache URL invalid; risk quotes fall back to Alpaca REST only");
            None
        }
    }
}
