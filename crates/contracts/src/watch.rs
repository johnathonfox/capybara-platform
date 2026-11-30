//! The index watch (DECISIONS 44): phase 1 of 24-hour monitoring for the
//! SOXL desk's underlying stocks, with the desk itself paused.
//!
//! Three producers, one store, two readers:
//! - `index-watch` (a batch job: it may touch vendors, never an LLM) posts
//!   the price events it detects ([`NewWatchEvent`]), the news it polls
//!   ([`NewWatchNews`]) and the board of trends ([`WatchBoard`]);
//! - agent-runner's triage worker claims untriaged news and reports a
//!   [`NewsTriage`]; core-api turns a triage into an event by its own rule
//!   ([`news_event_rule`]), never the model's say-so;
//! - telegram-bot sends each notifying event once; web-ui's `/watch` page
//!   shows all of it.
//!
//! Alerts only: nothing here places, blocks or changes an order (CLAUDE.md
//! principle 1). Hand-written and the only definition, so a change here is a
//! change to the wire: additive only, like `levels_ask`.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// What an event is about.
pub mod kind {
    /// Price moved a multiple of its ATR inside the move window.
    pub const MOVE: &str = "move";
    /// The session's first price is a multiple of ATR from the last close.
    pub const GAP: &str = "gap";
    /// Volume is running a multiple of its usual pace.
    pub const VOLUME: &str = "volume";
    /// A triaged news item core-api's rule says to report.
    pub const NEWS: &str = "news";

    pub fn is_known(k: &str) -> bool {
        matches!(k, MOVE | GAP | VOLUME | NEWS)
    }
}

/// How loud an event is. The telegram bot's own labels, lower-cased.
pub mod severity {
    pub const PAGE: &str = "page";
    pub const WARN: &str = "warn";
    pub const INFO: &str = "info";

    pub fn is_known(s: &str) -> bool {
        matches!(s, PAGE | WARN | INFO)
    }
}

/// A news item's triage lifecycle.
pub mod triage_state {
    /// Waiting for the triage worker.
    pub const PENDING: &str = "pending";
    /// Claimed by the worker; its lease runs.
    pub const CLAIMED: &str = "claimed";
    pub const DONE: &str = "done";
    /// The worker failed it, or its lease lapsed.
    pub const FAILED: &str = "failed";
    /// Older than the triage horizon when it arrived, or arrived while
    /// triage was off: shown, never triaged.
    pub const SKIPPED: &str = "skipped";
}

/// The model's sentiment label for a news item, for the watched names.
pub mod sentiment {
    pub const NEGATIVE: &str = "negative";
    pub const NEUTRAL: &str = "neutral";
    pub const POSITIVE: &str = "positive";

    pub fn is_known(s: &str) -> bool {
        matches!(s, NEGATIVE | NEUTRAL | POSITIVE)
    }
}

/// How much a news item could move the watched names, as the model labels
/// it.
pub mod impact {
    /// Could move a name or the group a lot (guidance cut, export ban, fab
    /// outage, acquisition, a regulator's action, an index change).
    pub const MAJOR: &str = "major";
    /// Name-specific and real, but routine (an analyst action, a contract).
    pub const MINOR: &str = "minor";
    /// Noise: recaps, listicles, price-move stories with nothing new.
    pub const NONE: &str = "none";

    pub fn is_known(s: &str) -> bool {
        matches!(s, MAJOR | MINOR | NONE)
    }
}

/// Longest title and detail core-api keeps; longer ones are cut at a
/// character boundary, never refused.
pub const TITLE_MAX_CHARS: usize = 120;
pub const DETAIL_MAX_CHARS: usize = 600;
/// Longest triage note kept (the model's one-line reason).
pub const NOTE_MAX_CHARS: usize = 280;
/// Most items one post may carry.
pub const MAX_BATCH: usize = 200;

/// `s` cut to `max` characters at a character boundary, trimmed.
pub fn clip(s: &str, max: usize) -> String {
    let t = s.trim();
    match t.char_indices().nth(max) {
        Some((i, _)) => t[..i].trim_end().to_string(),
        None => t.to_string(),
    }
}

/// One detected event, as the watch posts it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewWatchEvent {
    /// The watch's own idempotency key (`move:NVDA:down:<minute>`): a repost
    /// after a retry or restart is a no-op.
    pub dedupe_key: String,
    pub kind: String,
    /// The vendor symbol (`NVDA`, `SOXL`).
    pub symbol: String,
    pub severity: String,
    pub title: String,
    pub detail: String,
    #[serde(default)]
    pub url: Option<String>,
    /// When the watch saw it (the snapshot's time), Unix ns.
    pub observed_at_ns: i64,
    /// Whether the telegram bot sends it. Every event is on the board; only
    /// the bad ones page the phone.
    pub notify: bool,
}

/// A stored event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchEvent {
    pub id: i64,
    pub kind: String,
    pub symbol: String,
    pub severity: String,
    pub title: String,
    pub detail: String,
    #[serde(default)]
    pub url: Option<String>,
    pub observed_at_ns: i64,
    pub created_at_ns: i64,
    pub notify: bool,
    /// The news item an event of kind `news` came from.
    #[serde(default)]
    pub news_id: Option<i64>,
}

/// One polled news item. Headline and summary are untrusted vendor text,
/// already cleaned and capped by `context-sources`; nothing downstream
/// treats them as instructions (CLAUDE.md legacy lessons).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewWatchNews {
    /// A hash of the vendor's url and headline: the same article polled
    /// twice is one row.
    pub dedupe_key: String,
    pub published_at_ns: i64,
    #[serde(default)]
    pub publisher: Option<String>,
    pub headline: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// The article's symbols that are watched (never empty).
    pub symbols: Vec<String>,
}

/// The model's reading of one news item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewsTriage {
    pub sentiment: String,
    pub impact: String,
    /// One line on why, at most [`NOTE_MAX_CHARS`] (cut, never refused).
    pub note: String,
}

impl NewsTriage {
    /// The closed labels this wire allows, or the first one that is not.
    pub fn check_labels(&self) -> Result<(), String> {
        if !sentiment::is_known(&self.sentiment) {
            return Err(format!("unknown sentiment {:?}", self.sentiment));
        }
        if !impact::is_known(&self.impact) {
            return Err(format!("unknown impact {:?}", self.impact));
        }
        Ok(())
    }
}

/// Whether, and how loudly, a triaged item is reported: core-api's rule,
/// over the closed labels only. Negative and major pages; negative and
/// minor warns; major but not negative is sent as information (an
/// acquisition can move the group either way); everything else stays on the
/// board.
pub fn news_event_rule(t: &NewsTriage) -> Option<&'static str> {
    match (t.sentiment.as_str(), t.impact.as_str()) {
        (sentiment::NEGATIVE, impact::MAJOR) => Some(severity::PAGE),
        (sentiment::NEGATIVE, impact::MINOR) => Some(severity::WARN),
        (_, impact::MAJOR) => Some(severity::INFO),
        _ => None,
    }
}

/// A stored news item and its triage, if any.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchNews {
    pub id: i64,
    pub published_at_ns: i64,
    #[serde(default)]
    pub publisher: Option<String>,
    pub headline: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    pub symbols: Vec<String>,
    pub triage_state: String,
    #[serde(default)]
    pub triage: Option<NewsTriage>,
    #[serde(default)]
    pub triage_error: Option<String>,
}

/// What the triage worker reports for one claimed item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriageReport {
    pub triage: NewsTriage,
    pub cost_usd: Decimal,
    #[serde(default)]
    pub model: Option<String>,
}

/// A failed triage: what it cost and a short kind, never model text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriageFailure {
    pub cost_usd: Decimal,
    pub error: String,
}

/// The day's triage spend against its cap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriageBudget {
    pub day: String,
    pub spent_usd: Decimal,
    pub reserved_usd: Decimal,
    pub cap_usd: Decimal,
    pub pending: i64,
}

/// One watched name on the board. Every derived figure is computed by the
/// watch from vendor bars and snapshots (decimal, never float); absent where
/// the vendor gave too little to compute it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardRow {
    pub symbol: String,
    /// `constituent` or `fund` (SOXL).
    pub role: String,
    #[serde(default)]
    pub last: Option<Decimal>,
    #[serde(default)]
    pub last_trade_ns: Option<i64>,
    #[serde(default)]
    pub prev_close: Option<Decimal>,
    /// Percent from the previous close.
    #[serde(default)]
    pub change_pct: Option<Decimal>,
    /// Percent over the last 5 and 20 completed sessions, to the last price.
    #[serde(default)]
    pub change_5d_pct: Option<Decimal>,
    #[serde(default)]
    pub change_20d_pct: Option<Decimal>,
    #[serde(default)]
    pub atr14: Option<Decimal>,
    /// ATR as a percent of the previous close.
    #[serde(default)]
    pub atr_pct: Option<Decimal>,
    /// Last price against the oldest sample in the move window, in ATRs
    /// (signed).
    #[serde(default)]
    pub move_window_atr: Option<Decimal>,
    /// Today's volume against the 20-session average, paced by how much of
    /// the session has passed.
    #[serde(default)]
    pub rel_volume: Option<Decimal>,
    /// The last 20 completed closes, oldest first, for the sparkline.
    #[serde(default)]
    pub closes: Vec<Decimal>,
}

/// The whole board, replaced on every watch tick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchBoard {
    pub as_of_ns: i64,
    /// core-api's session phase when the watch ticked.
    #[serde(default)]
    pub session_phase: Option<String>,
    pub move_window_mins: i64,
    pub rows: Vec<BoardRow>,
}

/// The watch's own report of itself, stored with the board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchHeartbeat {
    pub last_tick_ns: i64,
    #[serde(default)]
    pub last_news_poll_ns: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str, i: &str) -> NewsTriage {
        NewsTriage {
            sentiment: s.into(),
            impact: i.into(),
            note: String::new(),
        }
    }

    #[test]
    fn the_rule_pages_only_negative_major_and_never_reports_noise() {
        assert_eq!(news_event_rule(&t("negative", "major")), Some("page"));
        assert_eq!(news_event_rule(&t("negative", "minor")), Some("warn"));
        assert_eq!(news_event_rule(&t("positive", "major")), Some("info"));
        assert_eq!(news_event_rule(&t("neutral", "major")), Some("info"));
        assert_eq!(news_event_rule(&t("negative", "none")), None);
        assert_eq!(news_event_rule(&t("positive", "minor")), None);
        assert_eq!(news_event_rule(&t("neutral", "none")), None);
    }

    #[test]
    fn labels_are_closed() {
        assert!(t("negative", "major").check_labels().is_ok());
        assert!(t("bearish", "major").check_labels().is_err());
        assert!(t("negative", "huge").check_labels().is_err());
    }

    #[test]
    fn clip_cuts_at_a_character_boundary() {
        assert_eq!(clip("  héllo world  ", 5), "héllo");
        assert_eq!(clip("abc", 10), "abc");
        assert_eq!(clip("ab cd", 3), "ab");
    }
}
