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
    /// `TELEGRAM_OPERATOR_USER_ID`: the one Telegram user the bot answers.
    /// One, not a list: the platform has one operator (principle 9), and a
    /// second is a design change, not a config append. Unset => health only.
    pub operator_user_id: Option<i64>,
    /// `TELEGRAM_ALERT_CHAT_ID`: where alerts go. Defaults to the operator's
    /// user id, which is their private chat with the bot.
    pub alert_chat_id: Option<i64>,
    pub core_api_url: String,
    /// agent-runner's own report routes, read directly: core-api's proxies of
    /// them are human-only.
    pub agent_runner_url: String,
    /// `CORE_API_TOKEN`: the bearer sent to core-api. In this slice the
    /// Deployment fills it from `trading-secrets/BOT_SERVICE_TOKEN`; the slot
    /// has its own name so that slice 2's operator token (DECISIONS 25) is a
    /// Secret change, never a code change, and so the shared service secret
    /// is never confused with the bot's own credential. `None` => health only.
    pub core_api_token: Option<String>,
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
    /// `TELEGRAM_DIGEST_AT_ET`: `HH:MM` New York time for the daily digest,
    /// the human-visible sign that the bot is alive (every day: crypto trades
    /// weekends). Empty disables it. Default 08:15.
    pub digest_at_et: Option<(u32, u32)>,
}

/// Redacting `Debug`: whether each secret is present, never its value.
impl std::fmt::Debug for TelegramConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramConfig")
            .field("enabled", &self.enabled)
            .field("actions_enabled", &self.actions_enabled)
            .field("bot_token", &self.bot_token.as_ref().map(|_| "<redacted>"))
            .field("operator_user_id", &self.operator_user_id.is_some())
            .field("alert_chat_id", &self.alert_chat_id.is_some())
            .field("core_api_url", &self.core_api_url)
            .field("agent_runner_url", &self.agent_runner_url)
            .field(
                "core_api_token",
                &self.core_api_token.as_ref().map(|_| "<redacted>"),
            )
            .field("poll_secs", &self.poll_secs)
            .field("remind_mins", &self.remind_mins)
            .field("unknown_after", &self.unknown_after)
            .field("readyz_targets", &self.readyz_targets.len())
            .field("digest_at_et", &self.digest_at_et)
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

/// A Telegram user id: a positive integer, or nothing. A typo never admits
/// user id 0, and a list is refused rather than taking its first entry.
pub fn parse_id(raw: &str) -> Option<i64> {
    raw.trim().parse::<i64>().ok().filter(|id| *id > 0)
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

/// `"08:15"` -> `(8, 15)`; anything else (including empty) is `None`.
pub fn parse_hhmm(raw: &str) -> Option<(u32, u32)> {
    let (h, m) = raw.trim().split_once(':')?;
    let (h, m) = (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?);
    (h < 24 && m < 60).then_some((h, m))
}

impl TelegramConfig {
    pub fn from_env() -> Self {
        let operator_user_id = parse_id(&env_or("TELEGRAM_OPERATOR_USER_ID", ""));
        Self {
            enabled: env_bool("TELEGRAM_ENABLED", false),
            actions_enabled: env_bool("TELEGRAM_ACTIONS_ENABLED", false),
            bot_token: non_empty(std::env::var("TELEGRAM_BOT_TOKEN").ok()),
            alert_chat_id: std::env::var("TELEGRAM_ALERT_CHAT_ID")
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .or(operator_user_id),
            operator_user_id,
            core_api_url: env_or("CORE_API_URL", "http://localhost:8080"),
            agent_runner_url: env_or("AGENT_RUNNER_URL", "http://agent-runner:8080"),
            core_api_token: non_empty(std::env::var("CORE_API_TOKEN").ok()),
            poll_secs: env_parse("TELEGRAM_POLL_SECS", 30u64).max(5),
            remind_mins: env_parse("TELEGRAM_REMIND_MINS", 60u64).max(1),
            unknown_after: env_parse("TELEGRAM_UNKNOWN_AFTER", 3u32).max(1),
            readyz_targets: parse_targets(&env_or("TELEGRAM_READYZ_TARGETS", "")),
            digest_at_et: parse_hhmm(&env_or("TELEGRAM_DIGEST_AT_ET", "08:15")),
        }
    }

    /// The variables that must be set for the bot to serve, by name. Empty
    /// means it can.
    pub fn missing(&self) -> Vec<&'static str> {
        let mut m = Vec::new();
        if self.bot_token.is_none() {
            m.push("TELEGRAM_BOT_TOKEN");
        }
        if self.operator_user_id.is_none() {
            m.push("TELEGRAM_OPERATOR_USER_ID");
        }
        if self.core_api_token.is_none() {
            m.push("CORE_API_TOKEN");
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
            operator_user_id: Some(42),
            alert_chat_id: Some(42),
            core_api_url: "http://x".into(),
            agent_runner_url: "http://y".into(),
            core_api_token: Some("b".into()),
            poll_secs: 30,
            remind_mins: 60,
            unknown_after: 3,
            readyz_targets: vec![],
            digest_at_et: Some((8, 15)),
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
        c.operator_user_id = None;
        c.core_api_token = None;
        assert_eq!(c.missing(), ["TELEGRAM_OPERATOR_USER_ID", "CORE_API_TOKEN"]);
    }

    #[test]
    fn debug_never_prints_a_secret() {
        let s = format!("{:?}", cfg());
        assert!(!s.contains("\"t\"") && !s.contains("\"b\""));
        assert!(s.contains("<redacted>"));
    }

    #[test]
    fn one_operator_id_and_targets_parse_but_never_invent_a_value() {
        assert_eq!(parse_id(" 42 "), Some(42));
        assert_eq!(parse_id("0"), None, "0 is not a Telegram user id");
        assert_eq!(parse_id("-5"), None);
        assert_eq!(parse_id("1,2"), None, "a list is refused, not truncated");
        assert_eq!(parse_id(""), None);
        assert_eq!(
            parse_targets("a=http://a:8080/, broken ,b=http://b:8080"),
            vec![
                ("a".to_string(), "http://a:8080".to_string()),
                ("b".to_string(), "http://b:8080".to_string())
            ]
        );
        assert_eq!(parse_hhmm("08:15"), Some((8, 15)));
        assert_eq!(parse_hhmm("24:00"), None);
        assert_eq!(parse_hhmm(""), None, "empty disables the digest");
    }
}
