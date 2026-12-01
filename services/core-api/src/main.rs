//! Modular monolith: OMS (B), risk engine (C), submission arm (D),
//! reconciliation (E), auth (F). The ONLY path to the broker; one shared
//! client-side `RateGate` paces every outbound broker call. Phase 2.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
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

/// Broker-side dependencies built **before** the listener binds, so a broken
/// `instruments.yaml` or Kafka client config still exits non-zero instead of
/// becoming a permanently-unready pod. Neither touches the network here, and
/// neither is repaired by waiting.
struct BrokerDeps {
    registry: Arc<contracts::registry::Registry>,
    producer: Arc<bus::Producer>,
    client: Arc<TradingClient>,
}

/// Everything [`build_routes`] needs that was parsed before the bind.
struct BuildRoutes {
    pool: sqlx::PgPool,
    brokers: String,
    submit_cfg: Option<SubmitConfig>,
    reconcile_cfg: Option<ReconcileConfig>,
    auth_cfg: AuthConfig,
    broker_deps: Option<BrokerDeps>,
    system: core_api::system::SystemState,
    submission_settle: std::time::Duration,
    feeds_state: core_api::feeds::FeedsState,
    marketdata_feeds: core_api::marketdata_feeds::MarketdataFeedsConfig,
    idea_status: core_api::ideas::status::IdeaStatusState,
    brief_status: core_api::briefs::status::BriefStatusState,
    /// The instrument registry strategy briefs are checked against, loaded
    /// whether or not the submission arm is.
    brief_registry: Arc<contracts::registry::Registry>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let brokers = common::config::env_or("KAFKA_BROKERS", "localhost:9092");
    let pg = oms::db::PgConfig::from_env();

    // Pure env parsing: no I/O, and a bad value is a configuration error that
    // must keep exiting non-zero rather than becoming a degraded pod.
    let submit_cfg = SubmitConfig::from_env()?;
    let reconcile_cfg = ReconcileConfig::from_env()?;
    let auth_cfg = AuthConfig::from_env();
    // Gap #46: strict, like the configs above; a bad target list exits.
    let system = core_api::system::SystemState::new(core_api::system::SystemConfig::from_env()?)?;
    // Gap #56: the feed-handlers base URL (a bounded client).
    let feeds_state = core_api::feeds::FeedsState::from_env()?;
    // Gaps #74/#75: the idea worker's and scanner's own reports (bounded
    // clients; a wrong URL is a 503 per request, never a failed boot).
    let idea_status = core_api::ideas::status::IdeaStatusState::from_env()?;
    // Strategy briefs (DECISIONS 22): the brief worker's own report, and the
    // registry a brief's instrument must be in. A broken `instruments.yaml`
    // exits here, before bind.
    let brief_status = core_api::briefs::status::BriefStatusState::from_env()?;
    let brief_registry = Arc::new(contracts::registry::Registry::load_default()?);
    // Gap #59: strict too.
    let marketdata_feeds = core_api::marketdata_feeds::MarketdataFeedsConfig::from_env()?;
    // Gap #11: strict too; a bad SUBMISSION_SETTLE_SECS exits before bind.
    let submission_settle = core_api::submit::submissions::settle_from_env()?;

    let broker_deps = if submit_cfg.is_some() || reconcile_cfg.is_some() {
        Some(BrokerDeps {
            registry: Arc::new(contracts::registry::Registry::load_default()?),
            producer: Arc::new(bus::Producer::connect(&brokers)?),
            client: build_client(&submit_cfg),
        })
    } else {
        None
    };

    // O-3a: the listener binds and `/healthz` answers before any of the below
    // runs. Postgres arriving late used to cost core-api its whole surface for
    // the life of the process — login answered "Invalid username, password, or
    // code" because `/auth/*` did not exist at all, and a 404 is
    // indistinguishable from a rejection. Now it costs readiness until Postgres
    // arrives, and the routes mount whenever that is.
    common::server::run_service_deferred("core-api", move || async move {
        let pool = common::startup::connect_until_ready("postgres", || oms::db::connect(&pg)).await;

        // Only the CONNECT is retried. A migration failure means Postgres
        // answered and the schema is wrong; waiting does not repair that, so it
        // fails boot and the pod stays unready until someone fixes it.
        oms::db::run_migrations(&pool)
            .await
            .context("migrations failed; the schema is wrong and waiting will not repair it")?;

        Ok(build_routes(BuildRoutes {
            pool,
            brokers,
            submit_cfg,
            reconcile_cfg,
            auth_cfg,
            broker_deps,
            system,
            submission_settle,
            feeds_state,
            marketdata_feeds,
            idea_status,
            brief_status,
            brief_registry,
        })
        .await)
    })
    .await
}

/// The submission arm (D) plus the admin panic surface, and the two things the
/// rest of the assembly needs to know about them.
struct SubmitArm {
    router: Router,
    protect_deps: Option<core_api::submit::protect::ProtectDeps>,
    enabled: bool,
    /// Whether the risk path's optional dependencies work right now, for
    /// `GET /capabilities` (gap #47); re-probed every minute.
    risk_health: Arc<core_api::risk_health::RiskHealth>,
    /// The reconcile loop's beat and interval, when it runs (gap #45).
    reconcile: core_api::order_path::ReconcileHandle,
}

/// Below this many observed gaps, a 1st percentile is a single unlucky night
/// rather than a distribution (F-11). Shared by the risk cache and the
/// health probe, so "usable" means the same thing to both.
const GAP_MIN_SAMPLES: i32 = 100;
/// Beyond this, the window predates too much market to gate orders on. The
/// stats job silently stopping is the failure this bound exists to surface.
const GAP_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(60 * 60 * 24 * 30);

/// Build the D router, and start reconciliation (E) if it is configured.
async fn submit_arm(
    pool: &sqlx::PgPool,
    deps: BrokerDeps,
    submit_cfg: Option<SubmitConfig>,
    reconcile_cfg: Option<ReconcileConfig>,
    bot_followed_equities: bool,
) -> SubmitArm {
    let BrokerDeps {
        registry,
        producer,
        client,
    } = deps;

    // The R-BL9 fill trigger, handed to the OMS loop by the caller: that loop
    // is where a fill first becomes known, and a filled bot entry needs its
    // broker-held stop placed then — not one reconcile interval later.
    // One connection shared by the fill trigger, the reconcile sweep, and the
    // order path's risk gate (#165): all three judge the same touch.
    let quote_cache = connect_quote_cache().await;
    let quote_cache_connected = quote_cache.is_some();
    let protect_deps = Some(core_api::submit::protect::ProtectDeps {
        pool: pool.clone(),
        client: client.clone(),
        registry: registry.clone(),
        quote_cache: quote_cache.clone(),
    });

    // Gap #45: the loop records each pass on a beat that `GET
    // /system/order-path` reads. Built here, before the submission arm is
    // decided, because reconcile runs in reconcile-only mode too.
    let reconcile = reconcile_cfg.map(|rc| {
        let beat = Arc::new(core_api::reconcile::beat::ReconcileBeat::new(
            common::time::now_unix_ns(),
        ));
        let deps = ReconcileDeps {
            pool: pool.clone(),
            client: client.clone(),
            producer: producer.clone(),
            registry: registry.clone(),
            lookback: rc.lookback,
            pending_grace_ns: rc.pending_grace_ns,
            quote_cache: quote_cache.clone(),
        };
        let interval = rc.interval;
        tracing::info!("reconciliation ENABLED");
        let loop_beat = beat.clone();
        tokio::spawn(async move { sweep::run(deps, interval, loop_beat).await });
        (beat, interval)
    });
    if reconcile.is_none() {
        tracing::info!("reconciliation disabled");
    }

    match submit_cfg {
        Some(cfg) => {
            // None when the marketdata database is unreachable or
            // unconfigured. The gap check then degrades to Unknown, which
            // ALLOWS the order -- deliberate: failing closed here would block
            // every order on every instrument the moment a read-only
            // statistics database went away. Reported on /capabilities so the
            // operator can see it (gap #47).
            let marketdata_pool = connect_marketdata().await;
            let risk_health = Arc::new(
                core_api::risk_health::RiskHealth::new(
                    Some(quote_cache_connected),
                    Some(marketdata_pool.is_some()),
                )
                .with_quote_feed(client.equity_quote_feed().is_some()),
            );
            core_api::risk_health::spawn_probe(
                risk_health.clone(),
                core_api::risk_health::ProbeDeps {
                    quote_cache: quote_cache.clone(),
                    marketdata: marketdata_pool.clone(),
                    gap_min_samples: GAP_MIN_SAMPLES,
                    gap_max_age: GAP_MAX_AGE,
                    trading: Some(client.clone()),
                },
            );
            let state = SubmitState {
                pool: pool.clone(),
                client,
                producer,
                registry,
                limits: RiskLimits {
                    max_notional: cfg.max_notional,
                    max_qty: cfg.max_qty,
                },
                max_quote_age_ns: cfg.max_quote_age_ns,
                assets: Arc::new(core_api::risk::asset::AssetCache::new(cfg.shortability_ttl)),
                dynamic_equities: cfg.dynamic_equities,
                bot_followed_equities,
                open_orders: Arc::new(core_api::submit::open_orders_cache::OpenOrdersCache::new(
                    cfg.working_orders_cache_ttl,
                )),
                quote_cache,
                // F-11. The cache TTL is short because equity and position move
                // between orders; the STATISTIC itself is recomputed daily at
                // most, so a 5 minute TTL costs one query per instrument per
                // five minutes and never serves a figure the job has replaced.
                gap_stats: Arc::new(core_api::risk::gap_stats::GapStatsCache::new(
                    std::time::Duration::from_secs(300),
                    GAP_MIN_SAMPLES,
                    GAP_MAX_AGE,
                )),
                marketdata_pool,
                overnight_gap_kill_pct: cfg.overnight_gap_kill_pct,
            };
            tracing::info!("submission arm ENABLED");
            tracing::info!("emergency admin controls ENABLED");
            let admin_state = admin::AdminState {
                submit: state.clone(),
                // One guard for the whole process: axum clones AdminState per
                // request, and every clone must share the same in-flight state
                // or the guard against a concurrent second sweep guards nothing.
                panic_guard: Arc::new(admin::panic_guard::PanicGuard::new(
                    admin::panic_guard::PANIC_GUARD_TTL_NS,
                )),
            };
            SubmitArm {
                router: submit::router(state).merge(admin::router(admin_state)),
                protect_deps,
                enabled: true,
                risk_health,
                reconcile: reconcile.clone(),
            }
        }
        None => {
            tracing::info!("submission arm disabled");
            SubmitArm {
                router: Router::new(),
                protect_deps,
                enabled: false,
                // The fill trigger and reconcile still read the quote cache;
                // no marketdata pool is built without the submission arm.
                risk_health: {
                    let h = Arc::new(
                        core_api::risk_health::RiskHealth::new(Some(quote_cache_connected), None)
                            .with_quote_feed(client.equity_quote_feed().is_some()),
                    );
                    core_api::risk_health::spawn_probe(
                        h.clone(),
                        core_api::risk_health::ProbeDeps {
                            quote_cache: quote_cache.clone(),
                            marketdata: None,
                            gap_min_samples: GAP_MIN_SAMPLES,
                            gap_max_age: GAP_MAX_AGE,
                            trading: Some(client.clone()),
                        },
                    );
                    h
                },
                reconcile: reconcile.clone(),
            }
        }
    }
}

/// Assemble every route this process serves. Called from `boot`, so the pool is
/// present by construction — there is no "no DB" arm any more.
async fn build_routes(d: BuildRoutes) -> Router {
    let BuildRoutes {
        pool,
        brokers,
        submit_cfg,
        reconcile_cfg,
        auth_cfg,
        broker_deps,
        system,
        submission_settle,
        feeds_state,
        marketdata_feeds,
        idea_status,
        brief_status,
        brief_registry,
    } = d;

    // Gap #23: the session chip reads the order path's own client and its
    // cached `/v3/clock`, so it is taken before the arm consumes the deps.
    let session_client = broker_deps.as_ref().map(|d| d.client.clone());
    // SB-2: a brief that asks for shorts reads the broker's shortable flag
    // through the same paced client, behind its own cache. Following an
    // equity (#256) reads its listing through the same handle.
    let asset_lookup = match &session_client {
        Some(client) => core_api::risk::asset::AssetLookup::Broker {
            client: client.clone(),
            cache: Arc::new(core_api::risk::asset::AssetCache::new(
                submit_cfg
                    .as_ref()
                    .map(|c| c.shortability_ttl)
                    .unwrap_or(std::time::Duration::from_secs(300)),
            )),
        },
        None => core_api::risk::asset::AssetLookup::Unchecked,
    };
    // Followed equities (DECISIONS 23): read once, here, because the order
    // path and the registry's activation hold both ask `BOT_FOLLOWED_EQUITIES`.
    let followed_cfg = Arc::new(core_api::followed::FollowedConfig::from_env());
    tracing::info!(
        cap = followed_cfg.cap,
        bot_followed_equities = followed_cfg.bot_followed_equities,
        "followed equities ENABLED"
    );
    let arm = match broker_deps {
        Some(deps) => {
            submit_arm(
                &pool,
                deps,
                submit_cfg,
                reconcile_cfg,
                followed_cfg.bot_followed_equities,
            )
            .await
        }
        None => {
            tracing::info!("submission arm + reconciliation disabled");
            SubmitArm {
                router: Router::new(),
                protect_deps: None,
                enabled: false,
                risk_health: Arc::new(core_api::risk_health::RiskHealth::new(None, None)),
                reconcile: None,
            }
        }
    };

    // OMS consume loop (B), carrying the R-BL9 fill trigger.
    {
        let pool = pool.clone();
        let protect_deps = arm.protect_deps;
        tokio::spawn(async move {
            if let Err(err) = oms::consume::run(brokers, pool, protect_deps).await {
                tracing::error!(error = %err, "OMS consume loop exited");
            }
        });
    }

    // Strategy registry (M): `/strategies` routes, independent of the D
    // submission arm (no broker dependency).
    tracing::info!("strategy registry ENABLED");
    let strategy_registry_router =
        core_api::strategy_registry::router(core_api::strategy_registry::StrategyRegistryState {
            pool: pool.clone(),
            // DECISIONS 23, D5: where bots may not trade followed equities, a
            // version on a stock outside the registry is not activated.
            bot_followed_equities: followed_cfg.bot_followed_equities,
        });

    // Trade ideas (DECISIONS 21): `/ideas` routes plus the expiry/lease sweep.
    // Pool-only and order-free: nothing here can place, cancel or close an
    // order. The operator loads an idea into the ticket and submits it
    // through the order path like any other manual order.
    let ideas_cfg = std::sync::Arc::new(core_api::ideas::IdeasConfig::from_env());
    tracing::info!(
        daily_cap_usd = %ideas_cfg.daily_cost_cap_usd,
        adhoc_daily_max = ideas_cfg.adhoc_daily_max,
        "trade ideas ENABLED"
    );
    tokio::spawn(core_api::ideas::sweep::run(
        pool.clone(),
        std::time::Duration::from_secs(ideas_cfg.sweep_interval_secs.max(1)),
        ideas_cfg.max_attempts,
    ));
    let ideas_router = core_api::ideas::router(core_api::ideas::IdeasState {
        pool: pool.clone(),
        cfg: ideas_cfg,
    });

    // Strategy briefs (DECISIONS 22): `/briefs` routes plus their sweep. An
    // admin asks for a strategy; agent-runner's brief worker authors it and
    // registers it like the scheduled factory; the verdict shown is core-api's
    // own promotion record. Pool-only and order-free: activation stays the
    // separate admin step it always was.
    let briefs_cfg = Arc::new(core_api::briefs::BriefsConfig::from_env());
    tracing::info!(
        daily_cap_usd = %briefs_cfg.daily_cost_cap_usd,
        daily_max = briefs_cfg.daily_max,
        max_open = briefs_cfg.max_open,
        "strategy briefs ENABLED"
    );
    tokio::spawn(core_api::briefs::sweep::run(
        pool.clone(),
        std::time::Duration::from_secs(briefs_cfg.sweep_interval_secs.max(1)),
        core_api::briefs::db::Retry {
            max_attempts: briefs_cfg.max_attempts,
            requeue_for: chrono::Duration::hours(briefs_cfg.queued_max_age_hours.max(1)),
        },
    ));
    // Followed equities and the universe search (DECISIONS 23, #256). The
    // search reads `universe_facts` from its own lazy marketdata pool, as the
    // feed report does; a follow reads the broker's listing through the same
    // lookup briefs use, and fails closed when there is none. A brief on a
    // stock outside the registry follows it under the same cap (#258).
    let briefs_router = core_api::briefs::router(core_api::briefs::BriefsState {
        pool: pool.clone(),
        cfg: briefs_cfg,
        registry: brief_registry.clone(),
        assets: asset_lookup.clone(),
        followed: followed_cfg.clone(),
    });
    // "Ask the analyst" (DECISIONS 24): the worker's claim, result and fail,
    // and the ticket's read of an ask. The ask itself is in the submission
    // arm beside `GET /market/levels`. Pool-only.
    let analyst_cfg = Arc::new(core_api::analyst::AnalystConfig::from_env());
    tracing::info!(
        enabled = analyst_cfg.enabled,
        daily_cap_usd = %analyst_cfg.daily_cost_cap_usd,
        daily_max = analyst_cfg.daily_max,
        "levels analyst"
    );
    let analyst_router = core_api::analyst::router(core_api::analyst::AnalystState {
        pool: pool.clone(),
        cfg: analyst_cfg,
    });
    let followed_router = core_api::followed::router(core_api::followed::FollowedState {
        pool: pool.clone(),
        marketdata: core_api::marketdata_feeds::MarketdataFeedsState::lazy_pool(),
        registry: brief_registry,
        assets: asset_lookup,
        cfg: followed_cfg,
    });

    // Leaderboard (composite ranking, Slice N): `GET /leaderboard`, pool-only.
    tracing::info!("leaderboard ENABLED");
    let leaderboard_router = Router::new()
        .route(
            "/leaderboard",
            axum::routing::get(core_api::leaderboard::leaderboard),
        )
        .with_state(pool.clone());

    // Scanner boards (read-only display): `GET /scanner/{window}`, one of
    // premarket, regular, afterhours.
    // Mounted independently of the submission arm — it reads a Redis document
    // published by the `scanner` service and can no more place an order than
    // the leaderboard can. Its symbols are vendor tickers, not registry
    // instruments, so the order path would reject every one of them.
    tracing::info!("scanner board reads ENABLED");
    // Read-only net worth (DECISIONS 18): a human-only door to bank-sync.
    // core-api holds no bank data and never talks to Plaid.
    let banking_state = core_api::banking::BankingState::from_env();
    tracing::info!(configured = banking_state.configured(), "banking proxy");
    let banking_router = core_api::banking::router(banking_state);

    // The index watch (DECISIONS 44): always mounted, pool-only. It takes
    // what index-watch and the triage worker post; with neither armed it is
    // an empty board.
    let watch_cfg = core_api::watch::WatchConfig::from_env();
    tracing::info!(
        triage = watch_cfg.triage_enabled,
        daily_cap_usd = %watch_cfg.daily_cost_cap_usd,
        "index watch"
    );
    let watch_router = core_api::watch::router(core_api::watch::WatchState {
        pool: pool.clone(),
        cfg: std::sync::Arc::new(watch_cfg),
    });

    let scanner_router = core_api::scanner::router(core_api::scanner::ScannerState {
        redis: connect_scan_cache().await,
    });

    // Capabilities: mounted independently of the submission arm, unlike
    // everything else that arm gates. A client has to be able to ask "is
    // trading disarmed on purpose?" precisely when the submission arm is
    // absent, and to see paper-vs-live regardless. It still lives on the
    // protected surface, so it is unavailable when auth is enabled and the
    // caller is not authenticated.
    // Resolved once, here, because two things depend on it: what
    // `/capabilities` reports, and whether the MFA dev bypass is permitted to
    // engage at all.
    let mode = core_api::capabilities::mode_for(&common::config::env_or(
        "ALPACA_TRADING_REST_URL",
        "https://paper-api.alpaca.markets",
    ));
    let mfa_bypass =
        core_api::auth::config::resolve_mfa_bypass(auth_cfg.mfa_bypass_requested, mode);
    if auth_cfg.mfa_bypass_requested && !mfa_bypass {
        // Asked for and refused. Loud, because the operator believes it is on.
        tracing::error!(
            mode,
            "AUTH_DEV_BYPASS_MFA was requested but REFUSED: this deployment is not paper"
        );
    }
    if mfa_bypass {
        tracing::warn!("AUTH_DEV_BYPASS_MFA ACTIVE: logins do not verify TOTP");
    }

    let capabilities_router =
        core_api::capabilities::router(core_api::capabilities::CapabilitiesState {
            // The real routing outcome, so `GET /capabilities` cannot claim the
            // submission arm is armed when the router that carries it is empty.
            submit_enabled: arm.enabled,
            mode,
            mfa_bypass,
            risk_health: arm.risk_health,
            reconcile_enabled: arm.reconcile.is_some(),
        });
    let order_path_router = core_api::order_path::router(core_api::order_path::OrderPathState {
        pool: pool.clone(),
        reconcile: arm.reconcile.clone(),
        stale_after_secs: core_api::order_path::stale_after_secs(arm.reconcile.as_ref()),
        ack_grace_secs: common::config::env_parse("BROKER_UPDATE_ACK_GRACE_SECS", 120i64),
    });

    let protected_extra = arm
        .router
        .merge(strategy_registry_router)
        .merge(ideas_router)
        .merge(briefs_router)
        .merge(analyst_router)
        .merge(core_api::briefs::status::router(brief_status))
        .merge(followed_router)
        .merge(leaderboard_router)
        // Gap #10: pool-only, so the rejection history stays readable when
        // the submission arm is disarmed.
        .merge(core_api::submit::rejections::router(pool.clone()))
        // Gap #11: pool-only, so unconfirmed submissions stay listed after
        // the arm is disarmed (the rows outlive SUBMIT_ENABLED).
        .merge(core_api::submit::submissions::router(
            core_api::submit::submissions::SubmissionsState {
                pool: pool.clone(),
                settle: submission_settle,
            },
        ))
        // Gap #82: admin-only and pool-only, so sweep history stays readable
        // on a host that has just been disarmed.
        .merge(core_api::admin::history::router(pool.clone()))
        // DECISIONS 26: admin settings (the daily idea scan's pause), read by
        // idea-scout and the web UI, changed by an admin. Pool-only and
        // always mounted, whatever the submission arm.
        .merge(core_api::settings::router(pool.clone()))
        .merge(scanner_router)
        // Gap #56: feed-handlers' own arming report, passed through.
        .merge(core_api::feeds::router(feeds_state))
        // Gaps #74/#75: the idea worker's and the scanner's own reports.
        .merge(core_api::ideas::status::router(idea_status))
        // Gap #59: what each feed stored, from its own lazy marketdata pool
        // (independent of the arm and of the risk path's connection).
        .merge(core_api::marketdata_feeds::router(
            core_api::marketdata_feeds::MarketdataFeedsState::new(
                core_api::marketdata_feeds::MarketdataFeedsState::lazy_pool(),
                marketdata_feeds,
            ),
        ))
        .merge(banking_router)
        .merge(watch_router)
        .merge(capabilities_router)
        // Gap #23: always mounted; the schedule answers when there is no
        // broker client.
        .merge(core_api::market_session::router(
            core_api::market_session::MarketSessionState {
                client: session_client,
            },
        ))
        .merge(order_path_router)
        .merge(core_api::system::router(system));

    // Auth (F): wrap the protected surface (auth routes + D order routes) when
    // enabled. Disabled → the submit router as-is.
    if auth_cfg.enabled {
        let limiter = Arc::new(Mutex::new(RateLimiter::new(
            auth_cfg.rate_max,
            auth_cfg.rate_window_ns,
        )));
        let auth_state = AuthState {
            pool: pool.clone(),
            limiter,
            cookie_secure: auth_cfg.cookie_secure,
            session_ttl_ns: auth_cfg.session_ttl_ns,
            remember_ttl_ns: auth_cfg.remember_ttl_ns,
            mfa_bypass,
        };
        let mw_state = AuthMwState {
            pool,
            csrf_exempt_prefixes: Arc::new(auth_cfg.csrf_exempt_prefixes),
            bot_service_token: Arc::new(auth_cfg.bot_service_token.clone()),
            read_service_token: Arc::new(auth_cfg.read_service_token.clone()),
        };
        tracing::info!("auth ENABLED");
        auth_http::build_router(auth_state, mw_state, protected_extra)
    } else {
        tracing::warn!("auth DISABLED; order routes are unauthenticated");
        protected_extra
    }
}

/// Build the shared broker client from Alpaca env. When the submission arm is
/// configured its parsed creds/bases/pacing are used; otherwise reconcile-only
/// mode reads the same env directly with matching defaults.
fn build_client(submit_cfg: &Option<SubmitConfig>) -> Arc<TradingClient> {
    // Fails boot on a value it does not know, rather than quietly changing the
    // tape the risk check prices against.
    let quote_feed = submit::alpaca::equity_quote_feed_from_env().unwrap_or_else(|e| panic!("{e}"));
    if let Some(f) = quote_feed {
        tracing::info!(feed = ?f, "equity latest quotes pinned to a tape (ALPACA_QUOTE_FEED)");
    }
    let client = match submit_cfg {
        Some(cfg) => TradingClient::new(
            cfg.trading_base.clone(),
            cfg.data_base.clone(),
            cfg.key.clone(),
            cfg.secret.clone(),
            cfg.min_interval,
            cfg.http_timeout,
            cfg.http_connect_timeout,
        ),
        None => TradingClient::new(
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
        ),
    };
    Arc::new(client.with_equity_quote_feed(quote_feed))
}

/// Redis for the pre-market scanner's published board.
///
/// Separate from [`connect_quote_cache`] on purpose rather than by oversight:
/// that one is built inside the submission arm, so reusing it would make a
/// read-only display route disappear whenever `SUBMIT_ENABLED` is false. The
/// scanner has nothing to do with the order path and must not inherit its
/// gating.
///
/// `None` is a first-class answer here — `GET /scanner/{window}` then reports
/// `503`, which is the honest "we cannot tell whether anything gapped" rather
/// than an empty board.
async fn connect_scan_cache() -> Option<redis::aio::MultiplexedConnection> {
    let url = common::config::env_or("REDIS_URL", "redis://localhost:6379");
    match redis::Client::open(url.clone()) {
        Ok(client) => match client.get_multiplexed_async_connection().await {
            Ok(conn) => {
                tracing::info!(url = %url, "scan cache connected");
                Some(conn)
            }
            Err(e) => {
                tracing::warn!(error = %e, url = %url, "scan cache unreachable; /scanner/* will answer 503");
                None
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, url = %url, "scan cache url invalid; /scanner/* will answer 503");
            None
        }
    }
}

/// Read-only pool for the MARKETDATA database, where `instrument_gap_stats`
/// lives (`F-11`).
///
/// A separate instance from the trading database, not a second schema on it:
/// their sqlx migration sets collide. Returns `None` on any failure rather than
/// aborting startup — the gap check is a bound on new risk, not a dependency of
/// the order path, and core-api must still place orders when a statistics
/// database is down.
async fn connect_marketdata() -> Option<sqlx::PgPool> {
    let cfg = marketdata_store::PgConfig::from_env();
    match marketdata_store::connect(&cfg).await {
        Ok(pool) => {
            tracing::info!("overnight gap statistics ENABLED");
            Some(pool)
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "marketdata unreachable; overnight gap checks degrade to Unknown"
            );
            None
        }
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
