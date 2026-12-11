//! telegram-bot: alerts and read-only commands on the operator's phone, as a
//! thin client of core-api. Health-only unless `TELEGRAM_ENABLED` is true and
//! every credential is set (the warning names the variable, never its
//! value). Design: docs/superpowers/specs/2026-10-22-telegram-bot-design.md.

use std::sync::Arc;

use telegram_bot::alerts::Poller;
use telegram_bot::bot::{self, Deps, Health};
use telegram_bot::config::TelegramConfig;
use telegram_bot::core::CoreApi;
use telegram_bot::gate::Gate;
use teloxide::requests::Requester;
use tokio::sync::Mutex;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // The subscriber first, or the posture and "cannot serve" lines below are
    // written to nothing (common's runtimes init it too; it is idempotent).
    common::telemetry::init();
    let cfg = TelegramConfig::from_env();
    tracing::info!(?cfg, "telegram-bot posture");

    // `/livez` is the Deployment's liveness probe and must answer on every
    // path: health-only (alive, nothing to watch), booting, failed boot, and
    // serving (alive while the poll loop keeps completing cycles).
    let now = common::time::now_unix_ns();
    if !cfg.enabled {
        tracing::info!("TELEGRAM_ENABLED=false: serving health only");
        return common::server::run_service(
            "telegram-bot",
            bot::router(Arc::new(Health::idle(now))),
        )
        .await;
    }
    let missing = cfg.missing();
    if !missing.is_empty() {
        // Armed but unable to serve: alive, never ready, so the rollout wait
        // fails by name instead of a Ready pod that answers nobody. (Disabled
        // above is different: a host that chose not to run it is healthy.)
        tracing::warn!(
            ?missing,
            "telegram-bot cannot serve: set the named variables (serving health only, not ready)"
        );
        let livez = bot::router(Arc::new(Health::idle(now)));
        return common::server::run_service_deferred_with(
            "telegram-bot",
            livez,
            move || async move {
                anyhow::bail!("telegram-bot cannot serve: set {}", missing.join(", "))
            },
        )
        .await;
    }

    let health = Arc::new(Health::new(now, cfg.poll_secs));
    let livez = bot::router(health.clone());
    common::server::run_service_deferred_with("telegram-bot", livez, move || async move {
        let booted = boot(cfg, health.clone()).await;
        if booted.is_err() {
            // Health-only from here on: not ready, but alive, so the kubelet
            // leaves the pod to say why in its log.
            health.mark_idle();
        }
        booted
    })
    .await
}

/// Validate the token, register the commands, start the poller and the
/// dispatcher. `Err` keeps the service health-only (boot Err), never ready.
async fn boot(cfg: TelegramConfig, health: Arc<Health>) -> anyhow::Result<axum::Router> {
    let token = cfg.bot_token.clone().expect("checked by missing()");
    let bearer = cfg.core_api_token.clone().expect("checked by missing()");
    let tg = bot::new_bot(&token);
    // getMe validates the token before anything else happens. It waits out a
    // network that is not up yet (a host reboot starts this pod before DNS
    // answers) and fails only on a token Telegram rejects; see
    // `bot::get_me_failure_is_final`. The wait costs readiness, nothing else:
    // `/healthz` and `/livez` are served throughout (common::startup, O-3a).
    let me = common::startup::connect_until_ready("telegram", || async {
        match tg.get_me().await {
            Ok(me) => Ok(Ok(me)),
            Err(e) if bot::get_me_failure_is_final(&e) => Ok(Err(e)),
            Err(e) => Err(e),
        }
    })
    .await
    .map_err(|e| anyhow::anyhow!("telegram getMe failed: {e}"))?;
    tracing::info!(bot = %me.username(), "telegram token accepted");
    bot::set_commands(&tg).await;

    let core = CoreApi::new(cfg.core_api_url.clone(), bearer);
    let deps = Deps {
        gate: Gate::new(cfg.operator_user_id),
        poller: Arc::new(Mutex::new(Poller::new(cfg.clone(), core.clone()))),
        core,
        health,
        cfg: Arc::new(cfg),
    };
    let build =
        std::env::var("BUILD_SHA").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string());
    tokio::spawn(bot::run_poller(tg.clone(), deps.clone(), build));
    tokio::spawn(bot::run_dispatcher(tg, deps));
    // `/livez` is already mounted by `run_service_deferred_with`.
    Ok(axum::Router::new())
}
