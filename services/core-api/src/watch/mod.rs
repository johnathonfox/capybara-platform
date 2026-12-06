//! The index watch (DECISIONS 44): storage and routes for phase 1 of 24-hour
//! monitoring of the SOXL desk's underlying stocks, with the desk paused.
//!
//! Who does what:
//! - **index-watch** (service token; a batch job, the only one of these that
//!   touches a vendor) posts price events, polled news and the board.
//! - **agent-runner's triage worker** (service token) claims one untriaged
//!   item at a time behind its own spend cap, and reports the model's closed
//!   labels and what it cost. core-api decides from those labels alone
//!   whether the item becomes an event ([`contracts::watch::news_event_rule`]);
//!   the model's prose is a note on the board, never a decision.
//! - **telegram-bot** reads the notifying events after its cursor and sends
//!   each once; **web-ui**'s `/watch` page reads all of it.
//!
//! Alerts only. Nothing here reads or writes an order, a position or a
//! setting the order path uses.
pub mod db;
pub mod desk;
pub mod fundamentals;
pub mod http;
pub mod morning;
pub mod review;
pub mod sweep;

use rust_decimal::Decimal;

pub use http::{router, WatchState};

/// Every knob, read from env with defaults.
#[derive(Debug, Clone)]
pub struct WatchConfig {
    /// `WATCH_TRIAGE_ENABLED`: whether news is queued for triage at all. Off,
    /// news arrives as `skipped`: on the board, never triaged.
    pub triage_enabled: bool,
    /// LLM spend on triage per New York day (`WATCH_TRIAGE_DAILY_COST_CAP_USD`,
    /// $10, the desk budget the operator set). A claim is refused when the
    /// day's spend, plus every claimed item's cap, plus this one's would
    /// pass it.
    pub daily_cost_cap_usd: Decimal,
    /// A claim's lease; a claimed item not reported by then fails, counted
    /// at its cap.
    pub lease_secs: i64,
    /// News published longer ago than this when it arrives is `skipped`: a
    /// first poll after an outage backfills the board without paging the
    /// phone about yesterday.
    pub horizon_secs: i64,
    /// The 30-minute sweep (DECISIONS 45, W5): `WATCH_SWEEP_ENABLED`,
    /// `WATCH_SWEEP_INTERVAL_MINS` (30), `WATCH_SWEEP_MIN_GAP_MINS` (10: the
    /// soonest a wake can run one after the last), `WATCH_SWEEP_LEASE_SECS`
    /// (300). Its spend counts against the same daily cap as triage, and
    /// within it against `WATCH_SWEEP_DAILY_COST_CAP_USD` ($5).
    pub sweep: sweep::SweepConfig,
    /// The daily brief (DECISIONS 45, W6): `WATCH_MORNING_ENABLED`, due
    /// from `WATCH_MORNING_HOUR_PT` (5) each Pacific day,
    /// `WATCH_MORNING_LEASE_SECS` (300). Its spend counts against the same
    /// daily cap as triage and the sweep.
    pub morning: morning::MorningConfig,
    /// The frontier take on a page (W3): `WATCH_REVIEW_ENABLED`,
    /// `WATCH_REVIEW_DAILY_MAX` (6), `WATCH_REVIEW_DAILY_COST_CAP_USD` ($2,
    /// within the daily cap above), `WATCH_REVIEW_MAX_AGE_MINS` (60),
    /// `WATCH_REVIEW_LEASE_SECS` (300).
    pub review: review::ReviewConfig,
}

impl WatchConfig {
    pub fn from_env() -> Self {
        Self {
            triage_enabled: common::config::env_parse("WATCH_TRIAGE_ENABLED", false),
            daily_cost_cap_usd: dec_env("WATCH_TRIAGE_DAILY_COST_CAP_USD", Decimal::TEN),
            lease_secs: common::config::env_parse("WATCH_TRIAGE_LEASE_SECS", 120),
            horizon_secs: common::config::env_parse("WATCH_TRIAGE_HORIZON_SECS", 6 * 3600),
            sweep: sweep::SweepConfig {
                enabled: common::config::env_parse("WATCH_SWEEP_ENABLED", false),
                interval_mins: common::config::env_parse::<i64>("WATCH_SWEEP_INTERVAL_MINS", 30)
                    .max(5),
                min_gap_mins: common::config::env_parse::<i64>("WATCH_SWEEP_MIN_GAP_MINS", 10)
                    .max(1),
                lease_secs: common::config::env_parse::<i64>("WATCH_SWEEP_LEASE_SECS", 300)
                    .clamp(30, 1800),
                daily_cap_usd: dec_env("WATCH_SWEEP_DAILY_COST_CAP_USD", Decimal::new(5, 0)),
            },
            morning: morning::MorningConfig {
                enabled: common::config::env_parse("WATCH_MORNING_ENABLED", false),
                hour_pt: common::config::env_parse::<u32>("WATCH_MORNING_HOUR_PT", 5).min(23),
                lease_secs: common::config::env_parse::<i64>("WATCH_MORNING_LEASE_SECS", 300)
                    .clamp(30, 1800),
            },
            review: review::ReviewConfig {
                enabled: common::config::env_parse("WATCH_REVIEW_ENABLED", false),
                daily_max: common::config::env_parse::<i64>("WATCH_REVIEW_DAILY_MAX", 6).max(0),
                daily_cap_usd: dec_env("WATCH_REVIEW_DAILY_COST_CAP_USD", Decimal::new(2, 0)),
                max_age_mins: common::config::env_parse::<i64>("WATCH_REVIEW_MAX_AGE_MINS", 60)
                    .clamp(5, 24 * 60),
                wave_mins: common::config::env_parse::<i64>("WATCH_REVIEW_WAVE_MINS", 10)
                    .clamp(0, 120),
                settle_mins: common::config::env_parse::<i64>("WATCH_REVIEW_SETTLE_MINS", 2)
                    .clamp(0, 30),
                lease_secs: common::config::env_parse::<i64>("WATCH_REVIEW_LEASE_SECS", 300)
                    .clamp(30, 1800),
            },
        }
    }
}

fn dec_env(key: &str, default: Decimal) -> Decimal {
    match std::env::var(key) {
        Err(_) => default,
        Ok(raw) => raw.trim().parse().unwrap_or_else(|_| {
            tracing::warn!(
                env_var = key,
                "failed to parse {key} as Decimal; using default"
            );
            default
        }),
    }
}
