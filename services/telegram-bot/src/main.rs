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
    let cfg = TelegramConfig::from_env();
    tracing::info!(?cfg, "telegram-bot posture");

    if !cfg.enabled {
        tracing::info!("TELEGRAM_ENABLED=false: serving health only");
        return common::run("telegram-bot").await;
    }
    let missing = cfg.missing();
    if !missing.is_empty() {
        tracing::warn!(
            ?missing,
            "telegram-bot cannot serve: set the named variables (serving health only)"
        );
        return common::run("telegram-bot").await;
    }

    common::server::run_service_deferred("telegram-bot", move || async move {
        let token = cfg.bot_token.clone().expect("checked by missing()");
        let bearer = cfg.core_api_token.clone().expect("checked by missing()");
        let tg = bot::new_bot(&token);
        // getMe validates the token before anything else happens; a bad token
        // keeps the service health-only (boot Err), never ready.
        let me = tg
            .get_me()
            .await
            .map_err(|e| anyhow::anyhow!("telegram getMe failed: {e}"))?;
        tracing::info!(bot = %me.username(), "telegram token accepted");
        bot::set_commands(&tg).await;

        let core = CoreApi::new(cfg.core_api_url.clone(), bearer);
        let health = Arc::new(Health::new(common::time::now_unix_ns(), cfg.poll_secs));
        let deps = Deps {
            gate: Gate::new(cfg.operator_user_id),
            poller: Arc::new(Mutex::new(Poller::new(cfg.clone(), core.clone()))),
            core,
            health: health.clone(),
            cfg: Arc::new(cfg),
        };
        let build =
            std::env::var("BUILD_SHA").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").to_string());
        tokio::spawn(bot::run_poller(tg.clone(), deps.clone(), build));
        tokio::spawn(bot::run_dispatcher(tg, deps));
        Ok(bot::router(health))
    })
    .await
}
