//! Env-driven config. The bot token and the core-api bearer are read but
//! NEVER logged: `Debug` is redacting. Fail-closed posture belongs to the
//! caller (`main`): disabled, or a missing credential, means health-only.

use common::config::{env_or, env_parse};

#[derive(Clone)]
pub struct TelegramConfig {
    /// `TELEGRAM_ENABLED`: the whole service. Off in `base`; the paper host's
    /// overlay turns it on, and `scripts/check_overlay_policy.py` fails if
    /// any other overlay does.
    pub enabled: bool,
    /// `TELEGRAM_ACTIONS_ENABLED`: slice 2 (operator actions). Read now so the
    /// posture line shows it; nothing in this slice acts on it.
    pub actions_enabled: bool,
    /// `TELEGRAM_BOT_TOKEN` (the `telegram-secrets` Secret). `None` => health
    /// only.
    pub bot_token: Option<String>,
    /// `TELEGRAM_ALLOWED_USER_IDS`: comma-separated Telegram user ids. The
    /// platform has one operator (principle 9), so one id is the expected
    /// value; an empty list means health only.
    pub allowed_user_ids: Vec<i64>,
    /// `TELEGRAM_ALERT_CHAT_ID`: where alerts go. Defaults to the first
    /// allowed user id, which is that user's private chat.
    pub alert_chat_id: Option<i64>,
    pub core_api_url: String,
    /// agent-runner's own report routes, read directly: core-api's proxies of
    /// them are human-only.
    pub agent_runner_url: String,
    /// `BOT_SERVICE_TOKEN`: the bearer sent to core-api in this slice. `None`
    /// => health only.
    pub bot_service_token: Option<String>,
    /// `TELEGRAM_POLL_SECS`: the alert poller's cadence (30, the web-ui's).
    pub poll_secs: u64,
    /// `TELEGRAM_REMIND_MINS`: a reminder while a condition keeps firing.
    pub remind_mins: u64,
    /// `TELEGRAM_UNKNOWN_AFTER`: failed reads of one source in a row before
    /// "could not check" is said.
    pub unknown_after: u32,
    /// `TELEGRAM_READYZ_TARGETS`: `name=url,...`, the format of core-api's
    /// `SYSTEM_HEALTH_TARGETS`. Each `url/readyz` is probed directly, because
    /// core-api's `GET /system/health` is human-only.
    pub readyz_targets: Vec<(String, String)>,
}

/// Redacting `Debug`: whether each secret is present, never its value.
impl std::fmt::Debug for TelegramConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramConfig")
            .field("enabled", &self.enabled)
            .field("actions_enabled", &self.actions_enabled)
            .field("bot_token", &self.bot_token.as_ref().map(|_| "<redacted>"))
            .field("allowed_user_ids", &self.allowed_user_ids.len())
            .field("alert_chat_id", &self.alert_chat_id.is_some())
            .field("core_api_url", &self.core_api_url)
            .field("agent_runner_url", &self.agent_runner_url)
            .field(
                "bot_service_token",
                &self.bot_service_token.as_ref().map(|_| "<redacted>"),
            )
            .field("poll_secs", &self.poll_secs)
            .field("remind_mins", &self.remind_mins)
            .field("unknown_after", &self.unknown_after)
            .field("readyz_targets", &self.readyz_targets.len())
            .finish()
    }
}

fn env_bool(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(v) => matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes"),
        Err(_) => default,
    }
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.filter(|s| !s.trim().is_empty())
}

/// `"1, 2,x,3"` -> `[1, 2, 3]`: an unparseable entry is dropped, not
/// defaulted, so a typo cannot admit user id 0.
pub fn parse_ids(raw: &str) -> Vec<i64> {
    raw.split(',')
        .filter_map(|s| s.trim().parse::<i64>().ok())
        .collect()
}

/// `"a=http://a:8080,b=http://b:8080"` -> pairs; entries without `=` are
/// dropped. The same grammar as core-api's `SYSTEM_HEALTH_TARGETS`.
pub fn parse_targets(raw: &str) -> Vec<(String, String)> {
    raw.split(',')
        .filter_map(|e| {
            let (name, url) = e.trim().split_once('=')?;
            let (name, url) = (name.trim(), url.trim().trim_end_matches('/'));
            (!name.is_empty() && !url.is_empty()).then(|| (name.to_string(), url.to_string()))
        })
        .collect()
}

impl TelegramConfig {
    pub fn from_env() -> Self {
        let allowed_user_ids = parse_ids(&env_or("TELEGRAM_ALLOWED_USER_IDS", ""));
        Self {
            enabled: env_bool("TELEGRAM_ENABLED", false),
            actions_enabled: env_bool("TELEGRAM_ACTIONS_ENABLED", false),
            bot_token: non_empty(std::env::var("TELEGRAM_BOT_TOKEN").ok()),
            alert_chat_id: std::env::var("TELEGRAM_ALERT_CHAT_ID")
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .or_else(|| allowed_user_ids.first().copied()),
            allowed_user_ids,
            core_api_url: env_or("CORE_API_URL", "http://localhost:8080"),
            agent_runner_url: env_or("AGENT_RUNNER_URL", "http://agent-runner:8080"),
            bot_service_token: non_empty(std::env::var("BOT_SERVICE_TOKEN").ok()),
            poll_secs: env_parse("TELEGRAM_POLL_SECS", 30u64).max(5),
            remind_mins: env_parse("TELEGRAM_REMIND_MINS", 60u64).max(1),
            unknown_after: env_parse("TELEGRAM_UNKNOWN_AFTER", 3u32).max(1),
            readyz_targets: parse_targets(&env_or("TELEGRAM_READYZ_TARGETS", "")),
        }
    }

    /// The variables that must be set for the bot to serve, by name. Empty
    /// means it can.
    pub fn missing(&self) -> Vec<&'static str> {
        let mut m = Vec::new();
        if self.bot_token.is_none() {
            m.push("TELEGRAM_BOT_TOKEN");
        }
        if self.allowed_user_ids.is_empty() {
            m.push("TELEGRAM_ALLOWED_USER_IDS");
        }
        if self.bot_service_token.is_none() {
            m.push("BOT_SERVICE_TOKEN");
        }
        m
    }

    pub fn can_serve(&self) -> bool {
        self.enabled && self.missing().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> TelegramConfig {
        TelegramConfig {
            enabled: true,
            actions_enabled: false,
            bot_token: Some("t".into()),
            allowed_user_ids: vec![42],
            alert_chat_id: Some(42),
            core_api_url: "http://x".into(),
            agent_runner_url: "http://y".into(),
            bot_service_token: Some("b".into()),
            poll_secs: 30,
            remind_mins: 60,
            unknown_after: 3,
            readyz_targets: vec![],
        }
    }

    #[test]
    fn serves_only_when_enabled_with_every_credential() {
        assert!(cfg().can_serve());
        let mut c = cfg();
        c.enabled = false;
        assert!(!c.can_serve());
        let mut c = cfg();
        c.bot_token = None;
        assert_eq!(c.missing(), ["TELEGRAM_BOT_TOKEN"]);
        let mut c = cfg();
        c.allowed_user_ids.clear();
        c.bot_service_token = None;
        assert_eq!(
            c.missing(),
            ["TELEGRAM_ALLOWED_USER_IDS", "BOT_SERVICE_TOKEN"]
        );
    }

    #[test]
    fn debug_never_prints_a_secret() {
        let s = format!("{:?}", cfg());
        assert!(!s.contains("\"t\"") && !s.contains("\"b\""));
        assert!(s.contains("<redacted>"));
    }

    #[test]
    fn ids_and_targets_parse_leniently_but_never_invent_a_value() {
        assert_eq!(parse_ids(" 1, 2,x,3 ,"), vec![1, 2, 3]);
        assert!(parse_ids("").is_empty());
        assert_eq!(
            parse_targets("a=http://a:8080/, broken ,b=http://b:8080"),
            vec![
                ("a".to_string(), "http://a:8080".to_string()),
                ("b".to_string(), "http://b:8080".to_string())
            ]
        );
    }
}
