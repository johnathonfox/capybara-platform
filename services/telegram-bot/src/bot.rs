//! The Telegram side: the dispatcher (gate → command → core-api → reply),
//! the sender the alert poller uses, the poll loop with its daily digest,
//! and the liveness the Deployment probes. Long polling, one consumer per
//! token.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use chrono::{NaiveDate, NaiveTime, TimeZone};
use teloxide::adaptors::throttle::Limits;
use teloxide::adaptors::Throttle;
use teloxide::dispatching::UpdateFilterExt;
use teloxide::error_handlers::ErrorHandler;
use teloxide::prelude::*;
use teloxide::types::{AllowedUpdate, ChatMemberUpdated, ParseMode};
use teloxide::update_listeners::Polling;
use teloxide::utils::command::BotCommands;
use teloxide::{ApiError, RequestError};
use tokio::sync::Mutex;

use crate::alerts::state::Severity;
use crate::alerts::Poller;
use crate::commands::{orders_limit, Cmd};
use crate::config::TelegramConfig;
use crate::core::CoreApi;
use crate::gate::Gate;
use crate::render;

pub type Tg = Throttle<Bot>;

const NS: i64 = 1_000_000_000;

/// What the Deployment's liveness probe and the daily digest read: the
/// poller's last completed cycle, failed sends, and the start time. The
/// cycle always completes (every read has a timeout), so a stale
/// `last_cycle_ns` means a wedged loop, which a restart does fix; a dead
/// core-api does not move it. `idle` means there is no poll loop to watch
/// (disabled, a credential missing, or the boot failed): the pod is
/// health-only on purpose, and `/livez` must say alive, or the kubelet
/// turns "health only" into a restart loop.
pub struct Health {
    pub started_ns: i64,
    pub last_cycle_ns: AtomicI64,
    pub sends_failed: AtomicU64,
    /// `3 * poll_secs + 60 s`: three missed cycles before `/livez` says so.
    pub stall_after_ns: i64,
    idle: AtomicBool,
}

impl Health {
    pub fn new(now_ns: i64, poll_secs: u64) -> Self {
        Self {
            started_ns: now_ns,
            last_cycle_ns: AtomicI64::new(now_ns),
            sends_failed: AtomicU64::new(0),
            stall_after_ns: (3 * poll_secs as i64 + 60) * NS,
            idle: AtomicBool::new(false),
        }
    }

    /// No poll loop will run: `/livez` is always alive.
    pub fn idle(now_ns: i64) -> Self {
        let h = Self::new(now_ns, 30);
        h.mark_idle();
        h
    }

    pub fn mark_idle(&self) {
        self.idle.store(true, Ordering::Relaxed);
    }

    pub fn stalled(&self, now_ns: i64) -> bool {
        !self.idle.load(Ordering::Relaxed)
            && now_ns - self.last_cycle_ns.load(Ordering::Relaxed) > self.stall_after_ns
    }
}

#[derive(Clone)]
pub struct Deps {
    pub cfg: Arc<TelegramConfig>,
    pub core: CoreApi,
    pub gate: Gate,
    pub poller: Arc<Mutex<Poller>>,
    pub health: Arc<Health>,
}

/// Telegram's own client: the long poll is held 10 s server-side
/// (`run_dispatcher`), so the deadline must clear it. teloxide's defaults
/// (connect 5 s, total 17 s) do; `core::client()`'s 10 s total is for
/// core-api, and would turn every idle poll into a timeout and a backoff.
pub fn new_bot(token: &str) -> Tg {
    let client = teloxide::net::default_reqwest_settings()
        .build()
        .expect("reqwest client");
    Bot::with_client(token, client).throttle(Limits::default())
}

/// Send one HTML message to the alert chat. INFO is delivered silently.
pub async fn send(bot: &Tg, chat: ChatId, text: &str, severity: Option<Severity>, health: &Health) {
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
            health.sends_failed.fetch_add(1, Ordering::Relaxed);
            // teloxide-core strips the token from a network error's URL
            // (errors.rs `hide_token`), so the Display is safe to log.
            tracing::warn!(error = %e, "telegram send failed");
        }
    }
}

/// The New York date and time of an instant.
fn new_york(now_ns: i64) -> (NaiveDate, NaiveTime) {
    let t = chrono_tz::America::New_York.timestamp_nanos(now_ns);
    (t.date_naive(), t.time())
}

/// Whether the digest for `today` is due and not yet sent. Pure, for tests.
pub fn digest_due(
    at: Option<(u32, u32)>,
    now_ns: i64,
    last_sent: Option<NaiveDate>,
) -> Option<NaiveDate> {
    let (h, m) = at?;
    let (date, time) = new_york(now_ns);
    let due = time >= NaiveTime::from_hms_opt(h, m, 0)?;
    (due && last_sent != Some(date)).then_some(date)
}

/// The poller loop: one cycle, announce, sleep. The first cycle ends with
/// the start-up line listing what is firing; once a day, after the digest
/// hour, a silent line proves the bot is alive.
pub async fn run_poller(bot: Tg, deps: Deps, build: String) {
    let chat = ChatId(deps.cfg.alert_chat_id.expect("checked at boot"));
    let mut first = true;
    // A redeploy after the digest hour does not re-send today's digest; the
    // start-up line already says the bot is up.
    let mut last_digest = digest_due(deps.cfg.digest_at_et, common::time::now_unix_ns(), None);
    loop {
        let now_ns = common::time::now_unix_ns();
        let (announcements, interval, startup, digest) = {
            let mut p = deps.poller.lock().await;
            let a = p.cycle(now_ns).await;
            deps.health
                .last_cycle_ns
                .store(common::time::now_unix_ns(), Ordering::Relaxed);
            let startup = first
                .then(|| render::startup(&build, p.mode.as_deref(), &p.firing(), &p.unchecked()));
            let digest = digest_due(deps.cfg.digest_at_et, now_ns, last_digest).map(|date| {
                let failed = deps.health.sends_failed.swap(0, Ordering::Relaxed);
                let text = render::digest(
                    p.mode.as_deref(),
                    &build,
                    (now_ns - deps.health.started_ns) / NS,
                    0,
                    failed,
                    &p.firing(),
                    &p.unchecked(),
                );
                (date, text)
            });
            (a, p.poll_interval(), startup, digest)
        };
        if let Some(text) = startup {
            send(&bot, chat, &text, None, &deps.health).await;
            first = false;
        } else {
            for a in announcements {
                send(&bot, chat, &a.text, Some(a.severity), &deps.health).await;
            }
        }
        if let Some((date, text)) = digest {
            send(&bot, chat, &text, Some(Severity::Info), &deps.health).await;
            last_digest = Some(date);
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
            render::status(caps.ok(), op.ok(), feeds.ok(), &p.firing(), &p.unchecked())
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
                .filter(|gate: Gate, msg: Message| gate.message(&msg))
                .filter_command::<Cmd>()
                .endpoint(on_command),
        )
        .branch(Update::filter_my_chat_member().endpoint(on_member))
}

/// Errors from the update listener. A 409 on getUpdates means another
/// consumer holds this token: two pods, or a leaked token being used to read
/// the operator's commands. That is a PAGE (once per ten minutes, since the
/// listener retries), not a line in a log nobody tails.
fn listener_errors(bot: Tg, chat: ChatId, deps: Deps) -> Arc<impl ErrorHandler<RequestError>> {
    let last_paged = Arc::new(AtomicI64::new(0));
    Arc::new(move |e: RequestError| {
        let (bot, deps, last_paged) = (bot.clone(), deps.clone(), last_paged.clone());
        async move {
            if matches!(e, RequestError::Api(ApiError::TerminatedByOtherGetUpdates)) {
                metrics::counter!("telegram_poll_conflicts_total").increment(1);
                tracing::error!("another consumer is polling this bot token (409 conflict)");
                let now = common::time::now_unix_ns();
                if now - last_paged.load(Ordering::Relaxed) > 10 * 60 * NS {
                    last_paged.store(now, Ordering::Relaxed);
                    let mode = deps.poller.lock().await.mode.clone();
                    send(
                        &bot,
                        chat,
                        &render::conflict(mode.as_deref()),
                        Some(Severity::Page),
                        &deps.health,
                    )
                    .await;
                }
            } else {
                tracing::warn!(error = %e, "telegram update listener error");
            }
        }
    })
}

pub async fn run_dispatcher(bot: Tg, deps: Deps) {
    let chat = ChatId(deps.cfg.alert_chat_id.expect("checked at boot"));
    // Only the update kinds the handler tree reads are fetched: an edited
    // message, a channel post or a business message never reaches the gate.
    let listener = Polling::builder(bot.clone())
        .timeout(Duration::from_secs(10))
        .allowed_updates(vec![
            AllowedUpdate::Message,
            AllowedUpdate::CallbackQuery,
            AllowedUpdate::MyChatMember,
        ])
        .drop_pending_updates()
        .build();
    let errors = listener_errors(bot.clone(), chat, deps.clone());
    let mut dispatcher = Dispatcher::builder(bot, handler())
        .dependencies(dptree::deps![deps.gate.clone(), deps])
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
    if let Err(e) = dispatcher
        .try_dispatch_with_listener(listener, errors)
        .await
    {
        // The dispatcher's own getMe failed after main's succeeded: no update
        // would ever be read, and nothing else (poller, /livez, /readyz)
        // would notice. Exit so the Deployment restarts the pod; a token that
        // is really bad lands health-only through main's own getMe.
        tracing::error!(error = %e, "telegram dispatcher could not start; exiting");
        std::process::exit(1);
    }
}

/// Whether a failed getMe at boot is final. Only a token Telegram rejects
/// is: waiting does not fix a bad credential, so boot fails and the pod says
/// why. Anything else (DNS not up yet, a refused connection, a Telegram 5xx,
/// a rate limit) is the network not being there yet, and boot keeps waiting
/// for it (2026-12-10: the paper host rebooted, the bot started before DNS
/// answered, gave up on one failed getMe and sat health-only for 13 hours).
pub fn get_me_failure_is_final(e: &RequestError) -> bool {
    matches!(e, RequestError::Api(ApiError::InvalidToken))
}

/// Register the command list with Telegram so the client offers it.
pub async fn set_commands(bot: &Tg) {
    if let Err(e) = bot.set_my_commands(Cmd::bot_commands()).await {
        tracing::warn!(error = %e, "set_my_commands failed");
    }
}

/// `GET /livez`: 503 once the poll loop has missed three cycles; always 200
/// while the service is health-only (no loop to miss). The Deployment's
/// liveness probe reads this, not `/healthz` (a fixed 200), and it is served
/// in every boot state (`run_service_deferred_with`).
async fn livez(State(h): State<Arc<Health>>) -> (StatusCode, String) {
    let now = common::time::now_unix_ns();
    if h.stalled(now) {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "poll loop stalled: last cycle {} s ago",
                (now - h.last_cycle_ns.load(Ordering::Relaxed)) / NS
            ),
        )
    } else {
        (StatusCode::OK, "ok".to_string())
    }
}

pub fn router(health: Arc<Health>) -> axum::Router {
    axum::Router::new()
        .route("/livez", get(livez))
        .with_state(health)
}

#[cfg(test)]
mod boot_tests {
    use super::*;

    #[test]
    fn only_a_rejected_token_ends_the_boot_wait() {
        assert!(get_me_failure_is_final(&RequestError::Api(
            ApiError::InvalidToken
        )));
        let dns = std::io::Error::other("failed to lookup address information");
        assert!(!get_me_failure_is_final(&RequestError::Io(Arc::new(dns))));
        assert!(!get_me_failure_is_final(&RequestError::RetryAfter(
            teloxide::types::Seconds::from_seconds(5)
        )));
        assert!(!get_me_failure_is_final(&RequestError::Api(
            ApiError::Unknown("Bad Gateway".into())
        )));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_digest_is_due_once_a_day_after_its_hour_in_new_york() {
        // 2026-10-23 12:00:00 UTC = 08:00 ET (EDT): before 08:15, not due.
        let noon_utc = chrono::NaiveDate::from_ymd_opt(2026, 10, 23)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_nanos_opt()
            .unwrap();
        assert_eq!(digest_due(Some((8, 15)), noon_utc, None), None);
        let later = noon_utc + 20 * 60 * NS; // 08:20 ET
        let today = chrono::NaiveDate::from_ymd_opt(2026, 10, 23).unwrap();
        assert_eq!(digest_due(Some((8, 15)), later, None), Some(today));
        assert_eq!(
            digest_due(Some((8, 15)), later, Some(today)),
            None,
            "sent already"
        );
        let yesterday = chrono::NaiveDate::from_ymd_opt(2026, 10, 22).unwrap();
        assert_eq!(
            digest_due(Some((8, 15)), later, Some(yesterday)),
            Some(today)
        );
        assert_eq!(digest_due(None, later, None), None, "disabled");
    }

    #[test]
    fn liveness_reads_the_last_completed_cycle_unless_idle() {
        let h = Health::new(1_000 * NS, 30);
        assert!(!h.stalled(1_000 * NS + 100 * NS));
        assert!(h.stalled(1_000 * NS + 151 * NS), "3 * 30 + 60 = 150 s");
        h.last_cycle_ns.store(1_200 * NS, Ordering::Relaxed);
        assert!(!h.stalled(1_300 * NS));
        // A failed boot, or no loop at all: alive forever.
        h.mark_idle();
        assert!(!h.stalled(1_000_000 * NS));
        assert!(!Health::idle(0).stalled(i64::MAX / 2));
    }

    #[tokio::test]
    async fn livez_is_served_and_answers_503_only_for_a_stalled_loop() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;
        let now = common::time::now_unix_ns();
        let fresh = Arc::new(Health::new(now, 30));
        let stalled = Arc::new(Health::new(now - 1_000 * NS, 30));
        let idle = Arc::new(Health::idle(now - 1_000 * NS));
        for (h, want) in [
            (fresh, StatusCode::OK),
            (stalled, StatusCode::SERVICE_UNAVAILABLE),
            (idle, StatusCode::OK),
        ] {
            let res = router(h)
                .oneshot(Request::get("/livez").body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), want);
        }
    }
}
