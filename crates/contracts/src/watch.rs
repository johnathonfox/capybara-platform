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

use std::collections::BTreeMap;

use crate::run_fingerprint::RunFingerprint;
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
    /// A constituent reports earnings today or the next session (dedupe
    /// `earnings:`), or has just reported (dedupe `earnings-result:`).
    pub const EARNINGS: &str = "earnings";

    pub fn is_known(k: &str) -> bool {
        matches!(k, MOVE | GAP | VOLUME | NEWS | EARNINGS)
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
    /// What produced it (absent from a worker older than the field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<RunFingerprint>,
}

/// A failed triage: what it cost and a short kind, never model text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriageFailure {
    pub cost_usd: Decimal,
    pub error: String,
    /// What produced it (absent from a worker older than the field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<RunFingerprint>,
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
    /// Last price against the oldest sample in the last five minutes, in
    /// ATRs (signed). Shown on the board only: nothing alerts or scores on
    /// it (operator 2026-12-04).
    #[serde(default)]
    pub move_5m_atr: Option<Decimal>,
    /// The same over fifteen minutes (operator 2026-12-16). Board only.
    #[serde(default)]
    pub move_15m_atr: Option<Decimal>,
    /// Where `last` came from when it is not the platform feed: `overnight`
    /// for a market marker read on Alpaca's overnight feed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_source: Option<String>,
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
    /// The constituents' index weights the composite used (DECISIONS 45):
    /// core-api prices a sweep's recommendation from them.
    #[serde(default)]
    pub weights: BTreeMap<String, Decimal>,
    /// Today's and the next session from the broker's calendar; `None` when
    /// the calendar could not be read (then nothing may assume a holiday).
    #[serde(default)]
    pub market: Option<WatchMarket>,
    /// The fund's daily sessions, oldest first, for the trend chart at the
    /// top of /watch; the last may be today's, still trading. Display only:
    /// DECISIONS 45 never scores, grades or recommends from the fund's
    /// price, and nothing that feeds a model reads this.
    #[serde(default)]
    pub trend: Vec<TrendBar>,
}

/// One session of the fund's daily chart (see [`WatchBoard::trend`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrendBar {
    /// The New York session date, YYYY-MM-DD.
    pub session: String,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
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

// ---------------------------------------------------------------------------
// Desk features on the watch (DECISIONS 45): the scores, the "why" line, news
// mood, and recommendations that go only to a notification area and are
// graded against what SOXL did afterwards. Nothing here is an order or an
// input to one.

/// Risk levels, lowest first.
pub mod risk_level {
    pub const LOW: &str = "low";
    pub const NORMAL: &str = "normal";
    pub const ELEVATED: &str = "elevated";
    pub const EXTREME: &str = "extreme";
    pub const ALL: [&str; 4] = [LOW, NORMAL, ELEVATED, EXTREME];

    /// 0 for low up to 3 for extreme; `None` for an unknown label.
    pub fn rank(level: &str) -> Option<u8> {
        match level {
            LOW => Some(0),
            NORMAL => Some(1),
            ELEVATED => Some(2),
            EXTREME => Some(3),
            _ => None,
        }
    }

    pub fn from_rank(r: u8) -> &'static str {
        match r {
            0 => LOW,
            1 => NORMAL,
            2 => ELEVATED,
            _ => EXTREME,
        }
    }
}

/// What a recommendation says. Long-only and never SOXS (DECISIONS 28): the
/// most bearish thing it can say is to stay flat.
pub mod action {
    /// Conditions the rules call bullish with acceptable risk.
    pub const CONSIDER_ENTRY: &str = "consider_entry";
    /// Neutral or conflicting: no trade.
    pub const WAIT: &str = "wait";
    /// Risk elevated or extreme: no new positions.
    pub const NO_NEW_ENTRIES: &str = "no_new_entries";
    /// Bearish: stay flat, or reduce a position held.
    pub const STAY_FLAT: &str = "stay_flat";
    pub const ALL: [&str; 4] = [CONSIDER_ENTRY, WAIT, NO_NEW_ENTRIES, STAY_FLAT];

    pub fn is_known(a: &str) -> bool {
        matches!(a, CONSIDER_ENTRY | WAIT | NO_NEW_ENTRIES | STAY_FLAT)
    }

    /// Which way SOXL has to go for the recommendation to have been right:
    /// `Some(true)` up, `Some(false)` down or flat, `None` not graded as a
    /// call (`wait` makes none).
    pub fn bullish(a: &str) -> Option<bool> {
        match a {
            CONSIDER_ENTRY => Some(true),
            NO_NEW_ENTRIES | STAY_FLAT => Some(false),
            _ => None,
        }
    }
}

/// Where a recommendation came from.
pub mod source {
    /// The design's decision table over the deterministic scores.
    pub const RULES: &str = "rules";
    /// The LLM sweep (DECISIONS 42/43).
    pub const SWEEP: &str = "sweep";

    pub fn is_known(s: &str) -> bool {
        matches!(s, RULES | SWEEP)
    }
}

/// The horizons a recommendation is graded at.
pub mod grade_horizon {
    /// One hour after issue, inside the same regular session.
    pub const H1: &str = "1h";
    /// The first regular close at or after issue.
    pub const CLOSE: &str = "close";
    /// The close one session after that.
    pub const D1: &str = "1d";
    /// The close five sessions after that.
    pub const D5: &str = "5d";
    pub const ALL: [&str; 4] = [H1, CLOSE, D1, D5];

    pub fn is_known(h: &str) -> bool {
        ALL.contains(&h)
    }
}

/// One input's share of a score, and what it saw.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Contribution {
    pub name: String,
    /// −100 to +100 for a direction input; a risk level for a risk input.
    pub value: String,
    /// What the input observed, in words and numbers.
    pub observed: String,
}

/// The direction score: −100 (bearish) to +100 (bullish), the mean of the
/// inputs that could be computed. The inputs and their equal weights are a
/// starting hypothesis, not a tested model (DECISIONS 45).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirectionScore {
    pub value: Decimal,
    pub horizon: String,
    pub contributions: Vec<Contribution>,
}

/// The risk level: the highest level any input reached.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RiskScore {
    pub level: String,
    pub contributions: Vec<Contribution>,
}

/// News mood over the last 24 hours, from the triage labels: −100 (all
/// negative) to +100 (all positive). Not the design's Desk Mood Index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewsMood {
    #[serde(default)]
    pub value: Option<Decimal>,
    pub positive: i64,
    pub neutral: i64,
    pub negative: i64,
    pub major: i64,
}

/// The desk's read this tick, stored as history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeskScores {
    pub as_of_ns: i64,
    #[serde(default)]
    pub direction: Option<DirectionScore>,
    pub risk: RiskScore,
    pub mood: NewsMood,
    /// The stance the rules give these scores (an `action`).
    pub stance: String,
    /// One line, from templates over the scores, never from a model.
    pub why: String,
    #[serde(default)]
    pub soxl_last: Option<Decimal>,
}

/// A recommendation as its source posts it. Sent to the notification area
/// only; never an order, never an input to one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRecommendation {
    pub dedupe_key: String,
    pub source: String,
    pub action: String,
    pub horizon: String,
    /// The plain-words reason (the rules' "why", or the sweep's thesis).
    pub why: String,
    #[serde(default)]
    pub evidence_for: Vec<String>,
    #[serde(default)]
    pub evidence_against: Vec<String>,
    /// What would make it wrong.
    #[serde(default)]
    pub invalidation: Vec<String>,
    pub issued_at_ns: i64,
    #[serde(default)]
    pub expires_at_ns: Option<i64>,
    /// SOXL's last trade when it was issued: what every grade measures from.
    pub soxl_price: Decimal,
    /// The scores behind it, as stored.
    #[serde(default)]
    pub scores: Option<serde_json::Value>,
    #[serde(default)]
    pub model: Option<String>,
    /// Each constituent's last price when it was issued: what the
    /// composite's grades measure from (operator 2026-11-30: everything
    /// about SOXL comes from the constituents).
    #[serde(default)]
    pub constituent_prices: BTreeMap<String, Decimal>,
    /// The index weights (percent) the composite used when it was issued:
    /// SOXX's holdings, the stand-in for the index's own (DECISIONS 41).
    #[serde(default)]
    pub constituent_weights: BTreeMap<String, Decimal>,
    /// The version of the source's definition that made it (the
    /// pre-registration's): the record is judged per version. `None` from a
    /// poster older than the field.
    #[serde(default)]
    pub version: Option<i32>,
}

/// One grade: the index-weighted composite's move from issue to the horizon,
/// which decides whether the call was right, and SOXL's beside it for
/// reference. Computed by core-api from the posted prices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Grade {
    pub horizon: String,
    pub at_ns: i64,
    /// SOXL's price and move (reference only).
    pub price: Decimal,
    pub return_pct: Decimal,
    #[serde(default)]
    pub hit: Option<bool>,
    /// The constituents' index-weighted mean move; absent on a grade made
    /// before the composite (2026-11-30).
    #[serde(default)]
    pub composite_return_pct: Option<Decimal>,
    #[serde(default)]
    pub constituents_used: Option<i64>,
}

/// What a grader posts for one horizon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewGrade {
    pub horizon: String,
    pub at_ns: i64,
    /// SOXL's price, for the reference column.
    pub price: Decimal,
    #[serde(default)]
    pub constituent_prices: BTreeMap<String, Decimal>,
}

/// The least share of the index weight a grade must price, at both ends,
/// for the composite's move to count.
pub const MIN_COMPOSITE_COVERAGE_PCT: i64 = 80;

/// The index-weighted mean percent move of the names priced at both ends,
/// the weights renormalized over them, and how many names that was; `None`
/// when they hold under [`MIN_COMPOSITE_COVERAGE_PCT`] of the weight priced
/// at issue.
pub fn composite_return(
    weights: &BTreeMap<String, Decimal>,
    at_issue: &BTreeMap<String, Decimal>,
    at_grade: &BTreeMap<String, Decimal>,
) -> Option<(Decimal, i64)> {
    let issued: Decimal = at_issue
        .iter()
        .filter(|(s, p)| **p > Decimal::ZERO && weights.get(*s).is_some_and(|w| *w > Decimal::ZERO))
        .map(|(s, _)| weights[s])
        .sum();
    let mut covered = Decimal::ZERO;
    let mut weighted = Decimal::ZERO;
    let mut n = 0i64;
    for (s, p) in at_issue.iter().filter(|(_, p)| **p > Decimal::ZERO) {
        let (Some(w), Some(g)) = (weights.get(s), at_grade.get(s)) else {
            continue;
        };
        if *w <= Decimal::ZERO || *g <= Decimal::ZERO {
            continue;
        }
        covered += *w;
        weighted += *w * (*g - *p) / *p;
        n += 1;
    }
    if issued.is_zero()
        || covered * Decimal::ONE_HUNDRED < issued * Decimal::from(MIN_COMPOSITE_COVERAGE_PCT)
    {
        return None;
    }
    Some(((weighted / covered * Decimal::ONE_HUNDRED).round_dp(2), n))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recommendation {
    pub id: i64,
    pub source: String,
    pub action: String,
    pub horizon: String,
    pub why: String,
    #[serde(default)]
    pub evidence_for: Vec<String>,
    #[serde(default)]
    pub evidence_against: Vec<String>,
    #[serde(default)]
    pub invalidation: Vec<String>,
    pub issued_at_ns: i64,
    #[serde(default)]
    pub expires_at_ns: Option<i64>,
    pub soxl_price: Decimal,
    #[serde(default)]
    pub model: Option<String>,
    pub grades: Vec<Grade>,
}

/// A version of a source, with or without anything graded yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordVersion {
    pub source: String,
    /// `None`: recommendations whose version was never stored.
    #[serde(default)]
    pub version: Option<i32>,
    /// The one running now; the others are history.
    pub current: bool,
    pub recommendations: i64,
}

/// An agent (a prompt, model and settings: `run_fingerprint`) that ran a
/// version's sweeps. One per tier is expected; more means the version
/// changed without a new number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordAgent {
    pub version: i32,
    pub tier: String,
    pub id: String,
    pub model: String,
    pub runs: i64,
    /// Its recommendations with a call graded at `1d`, and those right.
    pub calls_1d: i64,
    pub hits_1d: i64,
}

/// One cell of the track record: a version of a source, its action, at a
/// horizon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordRow {
    pub source: String,
    #[serde(default)]
    pub version: Option<i32>,
    pub action: String,
    pub horizon: String,
    pub graded: i64,
    pub hits: i64,
    #[serde(default)]
    pub hit_rate_pct: Option<Decimal>,
    /// SOXL's mean move after them (reference).
    #[serde(default)]
    pub mean_return_pct: Option<Decimal>,
    /// The composite's mean move after them: what the record is judged on.
    #[serde(default)]
    pub mean_composite_return_pct: Option<Decimal>,
}

/// The horizons a sweep may name. A sweep never speaks for months.
pub mod sweep_horizon {
    pub const INTRADAY: &str = "intraday";
    pub const DAYS: &str = "1-5d";
    pub const WEEKS: &str = "2-4w";
    pub const ALL: [&str; 3] = [INTRADAY, DAYS, WEEKS];

    pub fn is_known(h: &str) -> bool {
        matches!(h, INTRADAY | DAYS | WEEKS)
    }
}

/// The longest a sweep's read lasts, and the shortest.
pub const SWEEP_EXPIRY_MINS: (i64, i64) = (15, 240);
/// The longest thesis kept, and the most list items.
pub const SWEEP_THESIS_CHARS: usize = 600;

/// What the sweep model returns (DECISIONS 42/43/45). Strict: unknown keys
/// and labels are refused. It holds no figure core-api acts on but the
/// expiry; any number inside the text is the model's and is shown, never
/// used.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SweepOutput {
    pub risk_level: String,
    pub action: String,
    pub horizon: String,
    pub thesis: String,
    #[serde(default)]
    pub evidence_for: Vec<String>,
    #[serde(default)]
    pub evidence_against: Vec<String>,
    #[serde(default)]
    pub invalidation: Vec<String>,
    pub expires_in_mins: i64,
}

impl SweepOutput {
    /// The closed labels and the expiry's bounds, or the first fault.
    pub fn check(&self) -> Result<(), String> {
        if risk_level::rank(&self.risk_level).is_none() {
            return Err(format!("unknown risk_level {:?}", self.risk_level));
        }
        if !action::is_known(&self.action) {
            return Err(format!(
                "unknown action {:?} (long-only, never SOXS)",
                self.action
            ));
        }
        if !sweep_horizon::is_known(&self.horizon) {
            return Err(format!("unknown horizon {:?}", self.horizon));
        }
        let (lo, hi) = SWEEP_EXPIRY_MINS;
        if !(lo..=hi).contains(&self.expires_in_mins) {
            return Err(format!("expires_in_mins must be {lo}..={hi}"));
        }
        if self.thesis.trim().is_empty() {
            return Err("thesis is empty".into());
        }
        Ok(())
    }
}

/// What a sweep is claimed with: the facts it reads, all from core-api's
/// own store. News appears only as triage's labels and one-line notes,
/// never a vendor headline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SweepInput {
    pub as_of_ns: i64,
    /// Why this sweep runs: `schedule`, or the events or news that woke it.
    pub wake: String,
    #[serde(default)]
    pub scores: Option<serde_json::Value>,
    /// The composite and constituents: symbol, day, 5- and 20-day change,
    /// move in the window in ATRs, ATR %, relative volume.
    #[serde(default)]
    pub board: Vec<serde_json::Value>,
    #[serde(default)]
    pub events: Vec<serde_json::Value>,
    #[serde(default)]
    pub news: Vec<serde_json::Value>,
    /// The last sweep's read, for continuity.
    #[serde(default)]
    pub previous: Option<SweepOutput>,
    /// SOXL's and SOXS's flows: relative volume and off-exchange short-sale
    /// share, never price (operator 2026-11-30).
    #[serde(default)]
    pub flows: Vec<serde_json::Value>,
    /// The constituents' earnings: scheduled soon and reported lately.
    #[serde(default)]
    pub earnings: Option<serde_json::Value>,
    /// Today's and the next session (the broker's calendar), or `None`.
    #[serde(default)]
    pub market: Option<WatchMarket>,
}

/// A claimed sweep.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SweepClaim {
    pub id: i64,
    /// `cheap` or `frontier`: frontier when a page, or news labelled major
    /// or negative, woke it.
    pub tier: String,
    pub input: SweepInput,
}

/// What the sweep worker reports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SweepReport {
    pub output: SweepOutput,
    pub cost_usd: Decimal,
    #[serde(default)]
    pub model: Option<String>,
    /// What produced it (absent from a worker older than the field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<RunFingerprint>,
}

/// A stored sweep, for the page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sweep {
    pub id: i64,
    pub created_at_ns: i64,
    pub state: String,
    pub tier: String,
    pub wake: String,
    #[serde(default)]
    pub output: Option<SweepOutput>,
    pub cost_usd: Decimal,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub recommendation_id: Option<i64>,
}

/// One US equity session day from the broker's calendar (`/v2/calendar`):
/// regular hours, Eastern, "HH:MM". A date not in the calendar is not a
/// session day (a weekend or a holiday).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MarketDay {
    /// YYYY-MM-DD.
    pub date: String,
    pub open: String,
    pub close: String,
}

impl MarketDay {
    /// The regular session ends before 16:00 ET (a half day).
    pub fn early_close(&self) -> bool {
        self.close.as_str() < "16:00"
    }
}

/// The market as the watch saw it on its last calendar read: today's
/// session, or none (a weekend or a holiday), and the next one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchMarket {
    /// The New York date it describes, YYYY-MM-DD.
    pub today: String,
    #[serde(default)]
    pub today_session: Option<MarketDay>,
    #[serde(default)]
    pub next_session: Option<MarketDay>,
}

/// When in the day a company reports, as the vendor says.
pub mod report_time {
    pub const BEFORE_OPEN: &str = "before_open";
    pub const AFTER_CLOSE: &str = "after_close";
    pub const DURING_MARKET: &str = "during_market";
    pub const UNKNOWN: &str = "unknown";
    pub const ALL: [&str; 4] = [BEFORE_OPEN, AFTER_CLOSE, DURING_MARKET, UNKNOWN];
}

/// One constituent's earnings report, scheduled or out (operator
/// 2026-11-30: earnings first; revenue, margins and valuation later).
/// Finnhub's calendar: estimates before, actuals once reported.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchEarnings {
    pub symbol: String,
    /// The report date, YYYY-MM-DD.
    pub date: String,
    /// [`report_time`].
    pub time: String,
    #[serde(default)]
    pub eps_estimate: Option<Decimal>,
    #[serde(default)]
    pub eps_actual: Option<Decimal>,
    #[serde(default)]
    pub revenue_estimate: Option<Decimal>,
    #[serde(default)]
    pub revenue_actual: Option<Decimal>,
    #[serde(default)]
    pub fiscal_quarter: Option<i64>,
    #[serde(default)]
    pub fiscal_year: Option<i64>,
}

/// One constituent's EPS for one fiscal quarter, actual against estimate
/// (operator 2026-12-16: per-stock earnings history). Finnhub's
/// `/stock/earnings`: the last four quarters on the current plan. `period`
/// is the calendar quarter Finnhub files it under (YYYY-MM-DD), not the
/// report date; the calendar (`WatchEarnings`) has that, for recent reports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchEpsSurprise {
    pub symbol: String,
    pub fiscal_year: i64,
    pub fiscal_quarter: i64,
    /// YYYY-MM-DD.
    pub period: String,
    #[serde(default)]
    pub eps_estimate: Option<Decimal>,
    #[serde(default)]
    pub eps_actual: Option<Decimal>,
}

/// One constituent's fundamentals (W11, operator 2026-11-30: "revenue,
/// margins, or valuation"): Finnhub's basic financials, read once a New York
/// day by index-watch, for the daily brief only. Percentages are in percent
/// (a 75% gross margin is 75). `raw` is Finnhub's `metric` object as sent,
/// numbers only, kept so a key read wrong can be fixed from what was stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchFundamentals {
    pub symbol: String,
    /// The New York date it was read, YYYY-MM-DD.
    pub as_of: String,
    #[serde(default)]
    pub revenue_growth_ttm_yoy: Option<Decimal>,
    #[serde(default)]
    pub revenue_growth_quarterly_yoy: Option<Decimal>,
    #[serde(default)]
    pub gross_margin_ttm: Option<Decimal>,
    #[serde(default)]
    pub operating_margin_ttm: Option<Decimal>,
    #[serde(default)]
    pub net_margin_ttm: Option<Decimal>,
    #[serde(default)]
    pub pe_ttm: Option<Decimal>,
    #[serde(default)]
    pub ps_ttm: Option<Decimal>,
    /// Price over the next year's estimated EPS, as Finnhub computes it
    /// (`forwardPE`; operator 2026-12-17).
    #[serde(default)]
    pub forward_pe: Option<Decimal>,
    /// Forward P/E over expected EPS growth (`forwardPEG`): under 1 reads
    /// as cheap for the growth.
    #[serde(default)]
    pub forward_peg: Option<Decimal>,
    #[serde(default)]
    pub raw: Option<serde_json::Value>,
}

/// One day of FINRA's short-sale volume for one symbol: off-exchange trades
/// only (the TRFs and the ADF), not short interest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShortVolumeDay {
    /// The trade date, YYYY-MM-DD.
    pub day: String,
    pub symbol: String,
    pub short_volume: i64,
    pub short_exempt_volume: i64,
    pub total_volume: i64,
}

/// The most items in a morning brief's list, and the longest item.
pub const MORNING_LIST_MAX: usize = 6;
pub const MORNING_ITEM_CHARS: usize = 240;
/// The longest headline and summary kept.
pub const MORNING_HEADLINE_CHARS: usize = 140;
pub const MORNING_SUMMARY_CHARS: usize = 1500;

/// The daily brief (DECISIONS 45, W6): a report on what the watch, the
/// rules and the sweep already said, written once a day before the open.
/// It makes no call of its own (no action, nothing graded); its risk level
/// is the model's summary and decides nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MorningOutput {
    pub headline: String,
    pub summary: String,
    pub risk_level: String,
    /// What happened since the last close.
    #[serde(default)]
    pub overnight: Vec<String>,
    /// What to watch today: scheduled events, levels the snapshot names,
    /// names in focus.
    #[serde(default)]
    pub watch_today: Vec<String>,
    /// What could go wrong.
    #[serde(default)]
    pub risks: Vec<String>,
}

impl MorningOutput {
    pub fn check(&self) -> Result<(), String> {
        if risk_level::rank(&self.risk_level).is_none() {
            return Err(format!("unknown risk_level {:?}", self.risk_level));
        }
        if self.headline.trim().is_empty() {
            return Err("headline is empty".into());
        }
        if self.summary.trim().is_empty() {
            return Err("summary is empty".into());
        }
        Ok(())
    }
}

/// What a morning brief is claimed with, all from core-api's own store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MorningInput {
    pub as_of_ns: i64,
    /// The Pacific date the brief is for.
    pub day: String,
    #[serde(default)]
    pub scores: Option<serde_json::Value>,
    #[serde(default)]
    pub board: Vec<serde_json::Value>,
    #[serde(default)]
    pub events: Vec<serde_json::Value>,
    #[serde(default)]
    pub news: Vec<serde_json::Value>,
    /// The last day's sweep reads.
    #[serde(default)]
    pub sweeps: Vec<serde_json::Value>,
    /// The last day's recommendations, with their grades on the composite.
    #[serde(default)]
    pub recommendations: Vec<serde_json::Value>,
    /// SOXL's and SOXS's flows, as in the sweep.
    #[serde(default)]
    pub flows: Vec<serde_json::Value>,
    /// The constituents' earnings: scheduled soon and reported lately.
    #[serde(default)]
    pub earnings: Option<serde_json::Value>,
    /// Today's and the next session (the broker's calendar), or `None`.
    #[serde(default)]
    pub market: Option<WatchMarket>,
    /// The stocks' revenue growth, margins and valuation at the index
    /// weights (W11): quarterly background, not a 1–5 day signal.
    #[serde(default)]
    pub fundamentals: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MorningClaim {
    pub id: i64,
    pub day: String,
    pub input: MorningInput,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MorningReport {
    pub output: MorningOutput,
    pub cost_usd: Decimal,
    #[serde(default)]
    pub model: Option<String>,
    /// What produced it (absent from a worker older than the field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<RunFingerprint>,
}

/// A stored morning brief, for the page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MorningBrief {
    pub id: i64,
    pub day: String,
    pub created_at_ns: i64,
    pub state: String,
    #[serde(default)]
    pub output: Option<MorningOutput>,
    pub cost_usd: Decimal,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// A frontier model's take on a page (W3, operator 2026-12-03: "Review on
/// page alerts"): what it means for the index, what would confirm it and
/// what would undo it. A read sent to the phone, never a recommendation:
/// nothing grades it and nothing acts on it.
pub const REVIEW_TAKE_CHARS: usize = 700;
pub const REVIEW_ITEM_CHARS: usize = 200;
pub const REVIEW_LIST_MAX: usize = 3;

/// What core-api freezes for a review: the page itself, and around it the
/// same kind of snapshot the sweep reads (no fund price, no vendor headline).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewInput {
    pub as_of_ns: i64,
    /// The page: kind, symbol, severity, title, detail, when.
    pub event: serde_json::Value,
    /// The other pages of the same wave (within `WATCH_REVIEW_WAVE_MINS`
    /// of it), each as `event` is: one take covers them all.
    #[serde(default)]
    pub wave: Vec<serde_json::Value>,
    #[serde(default)]
    pub scores: Option<serde_json::Value>,
    #[serde(default)]
    pub board: Vec<serde_json::Value>,
    /// The last six hours' other events.
    #[serde(default)]
    pub events: Vec<serde_json::Value>,
    /// The last six hours' triaged news.
    #[serde(default)]
    pub news: Vec<serde_json::Value>,
    #[serde(default)]
    pub earnings: Option<serde_json::Value>,
    #[serde(default)]
    pub market: Option<WatchMarket>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewOutput {
    /// What the page means for the index's stocks, plainly.
    pub take: String,
    /// What would confirm it.
    #[serde(default)]
    pub confirms: Vec<String>,
    /// What would undo it.
    #[serde(default)]
    pub undoes: Vec<String>,
}

impl ReviewOutput {
    pub fn check(&self) -> Result<(), String> {
        if self.take.trim().is_empty() {
            return Err("take is empty".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewClaim {
    pub id: i64,
    pub event_id: i64,
    pub input: ReviewInput,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewReport {
    pub output: ReviewOutput,
    pub cost_usd: Decimal,
    #[serde(default)]
    pub model: Option<String>,
    /// What produced it (absent from a worker older than the field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<RunFingerprint>,
}

/// A finished review, for the phone and the page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchReview {
    pub id: i64,
    pub event_id: i64,
    pub symbol: String,
    /// The page's own title.
    pub event_title: String,
    /// Every page the take covers, the first one's included, in order.
    #[serde(default)]
    pub wave_symbols: Vec<String>,
    pub created_at_ns: i64,
    pub output: ReviewOutput,
    pub cost_usd: Decimal,
    #[serde(default)]
    pub model: Option<String>,
}

/// The index's stocks' prints today (W8, operator 2026-12-03: "Collect and
/// show only"): feed-handlers counts every SIP trade in the watched stocks
/// and reports how much printed off-exchange (FINRA's trade reporting
/// facilities, Alpaca exchange code `D`) and the block prints. A print has
/// no side: this says something is unusual, never which way. Display only:
/// no model, score or alert reads it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrintsReport {
    pub generated_at_ns: i64,
    /// The New York date counted, YYYY-MM-DD; `None` before the first print.
    #[serde(default)]
    pub day: Option<String>,
    /// When counting began for `day`: a restart mid-day counts from then.
    #[serde(default)]
    pub counting_since_ns: Option<i64>,
    /// A print at least this large in dollars is a block.
    pub block_notional_usd: Decimal,
    pub symbols: Vec<PrintStats>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrintStats {
    pub symbol: String,
    pub trades: u64,
    pub volume: Decimal,
    pub off_exchange_trades: u64,
    pub off_exchange_volume: Decimal,
    pub blocks: u64,
    pub block_notional: Decimal,
    pub off_exchange_blocks: u64,
    /// The largest blocks today, largest first (at most three).
    #[serde(default)]
    pub largest_blocks: Vec<BlockPrint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockPrint {
    pub at_ns: i64,
    pub price: Decimal,
    pub size: Decimal,
    /// Alpaca's exchange code; `D` is off-exchange.
    pub exchange: String,
}

/// SOXL's percent move from `from` to `to`, to two places.
pub fn return_pct(from: Decimal, to: Decimal) -> Decimal {
    if from.is_zero() {
        return Decimal::ZERO;
    }
    ((to - from) / from * Decimal::ONE_HUNDRED).round_dp(2)
}

/// Whether a call was right: bullish and SOXL rose, or bearish/cautious and
/// it did not. `None` for an action that makes no call.
pub fn grade_hit(action: &str, return_pct: Decimal) -> Option<bool> {
    action::bullish(action).map(|up| {
        if up {
            return_pct > Decimal::ZERO
        } else {
            return_pct <= Decimal::ZERO
        }
    })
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
    fn a_call_is_graded_by_its_direction_and_wait_makes_none() {
        use rust_decimal_macros::dec;
        assert_eq!(return_pct(dec!(40), dec!(41)), dec!(2.50));
        assert_eq!(grade_hit("consider_entry", dec!(0.4)), Some(true));
        assert_eq!(grade_hit("consider_entry", dec!(0)), Some(false));
        assert_eq!(grade_hit("stay_flat", dec!(0)), Some(true));
        assert_eq!(grade_hit("no_new_entries", dec!(-1)), Some(true));
        assert_eq!(grade_hit("no_new_entries", dec!(1)), Some(false));
        assert_eq!(grade_hit("wait", dec!(3)), None);
        assert_eq!(risk_level::rank("elevated"), Some(2));
        assert_eq!(risk_level::from_rank(3), "extreme");
    }

    #[test]
    fn the_composite_is_the_weighted_move_of_names_priced_at_both_ends() {
        use rust_decimal_macros::dec;
        let m = |v: &[(&str, Decimal)]| -> BTreeMap<String, Decimal> {
            v.iter().map(|(k, p)| (k.to_string(), *p)).collect()
        };
        let w = m(&[("A", dec!(50)), ("B", dec!(30)), ("C", dec!(20))]);
        let issue = m(&[("A", dec!(100)), ("B", dec!(50)), ("C", dec!(10))]);
        // +10%, -10%, +5%: 0.5*10 - 0.3*10 + 0.2*5 = +3%.
        let grade = m(&[("A", dec!(110)), ("B", dec!(45)), ("C", dec!(10.5))]);
        assert_eq!(composite_return(&w, &issue, &grade), Some((dec!(3.00), 3)));
        // A and B priced: 80% of the weight, renormalized: (5 - 3) / 0.8.
        let ab = m(&[("A", dec!(110)), ("B", dec!(45))]);
        assert_eq!(composite_return(&w, &issue, &ab), Some((dec!(2.50), 2)));
        // A and C: 70%, not enough.
        let ac = m(&[("A", dec!(110)), ("C", dec!(10.5))]);
        assert_eq!(composite_return(&w, &issue, &ac), None);
        // A name without a weight does not count.
        let unweighted = m(&[("Z", dec!(1))]);
        assert_eq!(composite_return(&w, &unweighted, &unweighted), None);
    }

    #[test]
    fn a_sweep_output_is_long_only_with_closed_labels() {
        let ok = SweepOutput {
            risk_level: "elevated".into(),
            action: "no_new_entries".into(),
            horizon: "1-5d".into(),
            thesis: "t".into(),
            evidence_for: vec![],
            evidence_against: vec![],
            invalidation: vec![],
            expires_in_mins: 60,
        };
        assert!(ok.check().is_ok());
        let mut bad = ok.clone();
        bad.action = "buy_soxs".into();
        assert!(bad.check().unwrap_err().contains("never SOXS"));
        let mut bad = ok.clone();
        bad.expires_in_mins = 600;
        assert!(bad.check().is_err());
        let mut bad = ok.clone();
        bad.horizon = "1-3m".into();
        assert!(bad.check().is_err());
        assert!(serde_json::from_str::<SweepOutput>(
            r#"{"risk_level":"low","action":"wait","horizon":"1-5d","thesis":"t","expires_in_mins":30,"size":100}"#
        )
        .is_err(), "unknown keys are refused");
    }

    #[test]
    fn clip_cuts_at_a_character_boundary() {
        assert_eq!(clip("  héllo world  ", 5), "héllo");
        assert_eq!(clip("abc", 10), "abc");
        assert_eq!(clip("ab cd", 3), "ab");
    }
}
