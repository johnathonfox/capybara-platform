//! The Telegram side: the dispatcher (gate → command → core-api → reply) and
//! the sender the alert poller uses. Long polling, one consumer per token.

use std::sync::Arc;
use std::time::Duration;

use teloxide::adaptors::throttle::Limits;
use teloxide::adaptors::Throttle;
use teloxide::dispatching::UpdateFilterExt;
use teloxide::error_handlers::LoggingErrorHandler;
use teloxide::prelude::*;
use teloxide::types::{ChatMemberUpdated, ParseMode};
use teloxide::update_listeners::Polling;
use teloxide::utils::command::BotCommands;
use tokio::sync::Mutex;

use crate::alerts::state::Severity;
use crate::alerts::Poller;
use crate::commands::{orders_limit, Cmd};
use crate::config::TelegramConfig;
use crate::core::CoreApi;
use crate::gate::Allowlist;
use crate::render;

pub type Tg = Throttle<Bot>;

#[derive(Clone)]
pub struct Deps {
    pub cfg: Arc<TelegramConfig>,
    pub core: CoreApi,
    pub allow: Allowlist,
    pub poller: Arc<Mutex<Poller>>,
}

pub fn new_bot(token: &str) -> Tg {
    Bot::with_client(token, crate::core::client()).throttle(Limits::default())
}

/// Send one HTML message to the alert chat. INFO is delivered silently.
pub async fn send(bot: &Tg, chat: ChatId, text: &str, severity: Option<Severity>) {
    let silent = matches!(severity, Some(Severity::Info));
    match bot
        .send_message(chat, text)
        .parse_mode(ParseMode::Html)
        .disable_notification(silent)
        .await
    {
        Ok(_) => metrics::counter!("telegram_sends_total", "outcome" => "ok").increment(1),
        Err(e) => {
            metrics::counter!("telegram_sends_total", "outcome" => "error").increment(1);
            tracing::warn!(error = %e, "telegram send failed");
        }
    }
}

/// The poller loop: one cycle, announce, sleep. The first cycle ends with
/// the start-up line listing what is firing.
pub async fn run_poller(bot: Tg, deps: Deps, build: String) {
    let chat = ChatId(deps.cfg.alert_chat_id.expect("checked at boot"));
    let mut first = true;
    loop {
        let now_ns = common::time::now_unix_ns();
        let (announcements, interval, startup) = {
            let mut p = deps.poller.lock().await;
            let a = p.cycle(now_ns).await;
            let startup = first.then(|| render::startup(&build, p.mode.as_deref(), &p.firing()));
            (a, p.poll_interval(), startup)
        };
        if let Some(text) = startup {
            send(&bot, chat, &text, None).await;
            first = false;
        } else {
            for a in announcements {
                send(&bot, chat, &a.text, Some(a.severity)).await;
            }
        }
        tokio::time::sleep(interval).await;
    }
}

async fn on_command(bot: Tg, msg: Message, cmd: Cmd, deps: Deps) -> ResponseResult<()> {
    let text = answer(&cmd, &deps).await;
    bot.send_message(msg.chat.id, text)
        .parse_mode(ParseMode::Html)
        .await?;
    Ok(())
}

/// The reply to one command: reads only, every figure core-api's own.
pub async fn answer(cmd: &Cmd, deps: &Deps) -> String {
    let c = &deps.core;
    let mode = deps.poller.lock().await.mode.clone();
    match cmd {
        Cmd::Help | Cmd::Start => render::help(deps.cfg.actions_enabled),
        Cmd::Status => {
            let (caps, op, feeds) = tokio::join!(
                c.get("/capabilities"),
                c.get("/system/order-path"),
                c.get("/feeds")
            );
            let p = deps.poller.lock().await;
            render::status(caps.ok(), op.ok(), feeds.ok(), &p.firing())
        }
        Cmd::Positions => {
            let (pos, ledger, prot) = tokio::join!(
                c.get("/positions"),
                c.get("/positions/ledger"),
                c.get("/positions/protection")
            );
            match pos.ok() {
                Some(p) => render::positions(p, ledger.ok(), prot.ok(), mode.as_deref()),
                None => could_not("positions", &pos),
            }
        }
        Cmd::Orders(arg) => {
            let f = c.get(&format!("/orders?limit={}", orders_limit(arg))).await;
            match f.ok() {
                Some(list) => render::orders(list, mode.as_deref()),
                None => could_not("orders", &f),
            }
        }
        Cmd::Account => {
            let f = c.get("/account/summary").await;
            match f.ok() {
                Some(a) => render::account(a, mode.as_deref()),
                None => could_not("the account", &f),
            }
        }
        Cmd::Ideas => {
            let f = c.get("/ideas?limit=50").await;
            match f.ok() {
                Some(list) => render::ideas(list, mode.as_deref()),
                None => could_not("ideas", &f),
            }
        }
        Cmd::Budget => {
            let (i, b) = tokio::join!(c.get("/ideas/budget"), c.get("/briefs/budget"));
            render::budget(i.ok(), b.ok())
        }
    }
}

fn could_not(what: &str, f: &crate::core::Fetch) -> String {
    let why = match f {
        crate::core::Fetch::Status(404, _) => "trading is disarmed on this host".to_string(),
        other => other.failure().unwrap_or_default(),
    };
    format!("Could not read {what}: {}.", render::esc(&why))
}

async fn on_member(bot: Tg, upd: ChatMemberUpdated) -> ResponseResult<()> {
    if crate::gate::should_leave(&upd) {
        metrics::counter!("telegram_group_left_total").increment(1);
        tracing::warn!(
            chat_id = upd.chat.id.0,
            "added to a non-private chat; leaving"
        );
        let _ = bot.leave_chat(upd.chat.id).await;
    }
    Ok(())
}

async fn dropped(upd: Arc<Update>) {
    metrics::counter!("telegram_updates_dropped_total").increment(1);
    tracing::debug!(update_id = upd.id.0, "update dropped by the gate");
}

/// The handler tree. Every branch that reads text is behind the gate.
pub fn handler() -> teloxide::dispatching::UpdateHandler<teloxide::RequestError> {
    dptree::entry()
        .branch(
            Update::filter_message()
                .filter(|allow: Allowlist, msg: Message| allow.message(&msg))
                .filter_command::<Cmd>()
                .endpoint(on_command),
        )
        .branch(Update::filter_my_chat_member().endpoint(on_member))
}

pub async fn run_dispatcher(bot: Tg, deps: Deps) {
    let listener = Polling::builder(bot.clone())
        .timeout(Duration::from_secs(10))
        .drop_pending_updates()
        .build();
    let mut dispatcher = Dispatcher::builder(bot, handler())
        .dependencies(dptree::deps![deps.allow.clone(), deps])
        .default_handler(dropped)
        .build();
    let token = dispatcher.shutdown_token();
    tokio::spawn(async move {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM");
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        if let Ok(f) = token.shutdown() {
            f.await;
        }
    });
    dispatcher
        .dispatch_with_listener(
            listener,
            LoggingErrorHandler::with_custom_text("telegram update listener error"),
        )
        .await;
}

/// Register the command list with Telegram so the client offers it.
pub async fn set_commands(bot: &Tg) {
    if let Err(e) = bot.set_my_commands(Cmd::bot_commands()).await {
        tracing::warn!(error = %e, "set_my_commands failed");
    }
}
