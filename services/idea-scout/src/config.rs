//! Every idea-scout knob, from env. Defaults are PLAN.md's ("Trade ideas"
//! section) and, for the structural filters, v1's
//! (`capybara-dashboard/app/config.py` `structural_filter_*`). The swing
//! funnel's (F-44 D, `IDEA_SWING_*`) are the design's
//! (`docs/superpowers/specs/2026-10-23-f44d-scout-swing-funnel-design.md`)
//! and resolve through the pure [`SwingConfig::resolve`].
//!
//! Every loader is a pure resolver over a knob reader (`get(key)`, `Some`
//! when set), so each is tested without touching the process environment,
//! with a `from_env` twin on the real one. The scout composes them all
//! ([`ScoutConfig::resolve`]); slice 3's dry run takes only the pieces a
//! scan reads ([`ScanConfig::resolve`], [`alpaca_config`],
//! [`massive_config`], [`finnhub_config`], [`text_limits`]), none of which
//! reads `IDEA_SCOUT_ENABLED`, core-api's URL or token, or FRED's keys.

use std::fmt::Display;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{anyhow, bail, Context};
use chrono::NaiveTime;
use context_sources::alpaca::{AlpacaConfig, Feed};
use context_sources::finnhub::FinnhubConfig;
use context_sources::fred::FredConfig;
use context_sources::massive::MassiveConfig;
use context_sources::TextLimits;
use contracts::idea_ops::funnel;
use rust_decimal::Decimal;

use crate::swing::names::SetupName;

#[derive(Debug, Clone)]
pub struct ScoutConfig {
    pub core_api_url: String,
    pub service_token: String,
    pub alpaca: AlpacaConfig,
    pub massive: MassiveConfig,
    pub finnhub: FinnhubConfig,
    pub fred: FredConfig,
    pub scan: ScanConfig,
    pub context: ContextConfig,
}

/// The post-close scan.
#[derive(Debug, Clone)]
pub struct ScanConfig {
    /// Run the scan at or after this New York time on a trading day.
    pub run_at_et: NaiveTime,
    /// Candidates handed to core-api per scan (PLAN: top 5).
    pub top_n: usize,
    /// Rows asked of the movers screener, per side.
    pub movers_top: u32,
    /// Symbols that get per-symbol bars and the full screener.
    pub shortlist: usize,
    /// Daily bars fetched per symbol; above the screener's 55-bar floor.
    pub bars_lookback: u32,
    pub min_price: Decimal,
    pub min_avg_volume_20d: Decimal,
    pub max_spread_bps: Decimal,
    /// v1: a candidate within this many trading days of earnings is dropped.
    pub earnings_blackout_days: i64,
    pub earnings_lookahead_days: i64,
    pub news_days_back: i64,
    pub news_min_articles: usize,
    /// v1 `_TOP_MOVER_BONUS`: movers always outrank non-movers.
    pub mover_bonus: Decimal,
    /// Which funnel the scan runs (`IDEA_SCAN_FUNNEL`, default `movers`).
    pub funnel: Funnel,
    /// The swing funnel's knobs. Resolved and validated whenever the scout
    /// is armed, whichever funnel runs, so a flip to `swing` cannot meet a
    /// bad value for the first time on the morning it is used.
    pub swing: SwingConfig,
}

/// The scan's funnel, selected by `IDEA_SCAN_FUNNEL=movers|swing`. The code
/// default and the base values stay `movers`; the paper host flips with one
/// overlay line once the dry-run record exists (the F-44 D design).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Funnel {
    /// Today's funnel: the session's biggest movers ranked by v1's
    /// composite (`scan.rs`).
    Movers,
    /// Named swing setups on liquid shares (`swing/`).
    Swing,
}

impl Funnel {
    /// The funnel's version, as `rank_facts.funnel` and the scout board
    /// name it (`contracts::idea_ops::funnel`).
    pub fn version(self) -> &'static str {
        match self {
            Funnel::Movers => funnel::MOVERS_V1,
            Funnel::Swing => funnel::SWING_V1,
        }
    }

    /// `IDEA_SCAN_FUNNEL` from `get` (`Some(raw)` when set): `movers` when
    /// unset; `movers` or `swing`, in any case and trimmed, when set; an
    /// error for anything else, so a misspelt funnel never quietly runs the
    /// other one.
    pub fn resolve(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let Some(raw) = get("IDEA_SCAN_FUNNEL") else {
            return Ok(Funnel::Movers);
        };
        match raw.trim().to_ascii_lowercase().as_str() {
            "movers" => Ok(Funnel::Movers),
            "swing" => Ok(Funnel::Swing),
            _ => bail!("IDEA_SCAN_FUNNEL={raw:?}: expected movers or swing"),
        }
    }
}

/// What the swing funnel puts in a candidate's `direction_hint`
/// (`IDEA_SWING_HINT=setup|structural|off`). A hint binds: the gate fails
/// an idea taken against it (`DirectionHintMismatch`), which is why it has a
/// values-only way down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwingHint {
    /// The admitted setup's side (the default).
    Setup,
    /// `long` only on a name the asset list says is not shortable, else
    /// none (SB-2's stance).
    Structural,
    /// No hint.
    Off,
}

/// The highest `IDEA_SWING_SHORTLIST`: a technical bound on stage 2's one
/// multi-symbol bars request, not a business knob. The request sends no
/// limit, so each symbol answers its whole window, `bars_window(80)` = 135
/// calendar days, about 95 sessions, before the trim to the newest 80. At
/// this cap that is 501 symbols (the benchmark too) x ~95 = ~47.6k bars:
/// five of the SDK's 10,000-bar pages.
pub const MAX_SWING_SHORTLIST: usize = 500;

/// The fewest daily bars (`IDEA_BARS_LOOKBACK`) the swing funnel can read:
/// its 60-session return and SMA50's slope over 10 bars both need 61. A
/// property of `swing_v1`'s definitions, not a knob.
pub const SWING_MIN_BARS_LOOKBACK: u32 = 61;

/// The cap tiers `IDEA_SWING_EXCLUDED_CAP_TIERS` accepts: the names
/// universe-facts writes (`tools/universe-facts`, #226), whose tests pin
/// that what it writes is this list.
pub const CAP_TIERS: [&str; 5] = ["nano", "micro", "small", "mid", "large"];

/// The swing funnel's knobs (`swing_v1`, F-44 D). Each is an operating
/// threshold from the design's tables, read from `IDEA_SWING_*` with the
/// design's default; the setups' own pattern constants are versioned in code
/// (`swing/setups.rs`), not configured. An empty list knob turns its rule
/// off.
///
/// Two defaults are the design's loosening order's first two steps, not its
/// tables' values: `IDEA_SWING_SHORTLIST` 300 -> 500 and
/// `IDEA_SWING_MAX_PER_SETUP` 2 -> 3. At 300 and 2 the slice-3 dry run
/// failed G3's yield; with both moves, cumulatively, the yield passed
/// (`docs/verification/2026-10-24-f44d-scan-dryrun.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwingConfig {
    /// Stage 1: a session close below this drops as `price_below_floor`
    /// (`IDEA_SWING_MIN_PRICE`, 5).
    pub min_price: Decimal,
    /// Stage 1: |one-day change %| above this drops as `move_too_extended`
    /// (`IDEA_SWING_MAX_ABS_CHANGE_PCT`, 12).
    pub max_abs_change_pct: Decimal,
    /// Stage 1: session close x volume below this drops as
    /// `dollar_volume_below_floor` (`IDEA_SWING_MIN_DOLLAR_VOLUME`,
    /// 20000000).
    pub min_dollar_volume: Decimal,
    /// Stage 1: the universe-facts cap tiers that drop as
    /// `cap_tier_excluded` (`IDEA_SWING_EXCLUDED_CAP_TIERS`, `nano,micro`;
    /// lowercased, each one of nano, micro, small, mid, large). Empty
    /// excludes no tier.
    pub excluded_cap_tiers: Vec<String>,
    /// Stage 1: the security types kept; any other drops as
    /// `asset_class_excluded` (`IDEA_SWING_ASSET_CLASSES`, `CS,ADRC,ETF`;
    /// Massive's `security_type` codes, uppercased). Empty keeps every type.
    pub asset_classes: Vec<String>,
    /// Stage 1: the SIC codes that drop as `blank_check`
    /// (`IDEA_SWING_EXCLUDE_SIC`, `6770`). Empty excludes none.
    pub exclude_sic: Vec<String>,
    /// Stage 1: the survivors kept, by dollar volume; the rest drop as
    /// `below_shortlist` (`IDEA_SWING_SHORTLIST`, 500, the loosening order's
    /// step 1; at most [`MAX_SWING_SHORTLIST`], at least `IDEA_SCAN_TOP_N`).
    pub shortlist: usize,
    /// Stage 2: the relative-strength benchmark, fetched with the shortlist
    /// (`IDEA_SWING_BENCHMARK`, `SPY`; an equity symbol).
    pub benchmark: String,
    /// Stage 2: a mean volume of the last 20 sessions below this drops as
    /// `avg_volume_below_floor` (`IDEA_SWING_MIN_AVG_VOLUME_20D`, 1000000).
    pub min_avg_volume_20d: Decimal,
    /// Stage 2: ATR(14) as a percent of the close above this drops as
    /// `too_volatile` (`IDEA_SWING_MAX_ATR_PCT`, 10).
    pub max_atr_pct: Decimal,
    /// Stage 2: a one-day move of more than this many ATRs drops as
    /// `move_too_extended_atr` (`IDEA_SWING_MAX_MOVE_ATR`, 3).
    pub max_move_atr: Decimal,
    /// Stage 2: a |20-session return %| above this drops as
    /// `run_too_extended` (`IDEA_SWING_MAX_RUN_20D_PCT`, 50).
    pub max_run_20d_pct: Decimal,
    /// Stage 2: the session's volume over the 20 sessions' mean before it,
    /// above this, drops as `volume_frenzy`
    /// (`IDEA_SWING_MAX_VOLUME_RATIO_20`, 5).
    pub max_volume_ratio_20: Decimal,
    /// Stage 2, `pinned_after_gap`: the close-to-close gap, in percent,
    /// that can start a pin (`IDEA_SWING_PIN_GAP_PCT`, 15).
    pub pin_gap_pct: Decimal,
    /// Stage 2, `pinned_after_gap`: the fewest narrow sessions that make a
    /// pin (`IDEA_SWING_PIN_MIN_SESSIONS`, 3).
    pub pin_min_sessions: usize,
    /// Stage 2, `pinned_after_gap`: a narrow session's widest range, high
    /// less low as a percent of its close (`IDEA_SWING_PIN_RANGE_PCT`, 1.5).
    pub pin_range_pct: Decimal,
    /// Stage 2: calendar days back from the session in which a corporate
    /// action drops the symbol as `corporate_action`
    /// (`IDEA_SWING_CA_LOOKBACK_DAYS`, 30).
    pub ca_lookback_days: i64,
    /// Stage 2: calendar days after the session in which one drops it as
    /// `pending_corporate_action` (`IDEA_SWING_CA_LOOKAHEAD_DAYS`, 20; 0
    /// turns the lookahead off).
    pub ca_lookahead_days: i64,
    /// Setups: the level's distance from the close, in percent, above which
    /// a setup fails as `level_too_far` (`IDEA_SWING_LEVEL_MAX_DIST_PCT`, 5;
    /// the manager's entry zone).
    pub level_max_dist_pct: Decimal,
    /// Setups: reward to risk from the setup's own geometry below which it
    /// fails as `geometry_rr_below_floor` (`IDEA_SWING_MIN_GEOMETRY_RR`,
    /// 1.5; the gate's floor).
    pub min_geometry_rr: Decimal,
    /// Setups: the stop's distance from the close, in ATRs, below which a
    /// setup fails as `stop_too_tight` (`IDEA_SWING_MIN_STOP_ATR`, 0.5; the
    /// gate's noise stop).
    pub min_stop_atr: Decimal,
    /// The armed setups, in tie order (`IDEA_SWING_SETUPS`, all six in
    /// [`SetupName::ALL`] order; non-empty, no repeats).
    pub setups: Vec<SetupName>,
    /// The walk: candidates per setup family before the rest drop as
    /// `setup_quota_full` (`IDEA_SWING_MAX_PER_SETUP`, 3, the loosening
    /// order's step 2).
    pub max_per_setup: usize,
    /// The candidates' direction hint (`IDEA_SWING_HINT`, `setup`).
    pub hint: SwingHint,
    /// Where the universe facts hash lives (`REDIS_URL`,
    /// `redis://redis:6379`, as the base `trading-config` sets it).
    pub redis_url: String,
}

/// A knob reader: `Some(raw)` when the key is set.
type Get<'a> = &'a dyn Fn(&str) -> Option<String>;

/// A decimal knob; an unparseable value is an error, never the default.
fn knob_dec(get: Get, key: &str, default: &str) -> anyhow::Result<Decimal> {
    let raw = get(key).unwrap_or_else(|| default.to_string());
    Decimal::from_str(raw.trim()).with_context(|| format!("{key}={raw:?} is not a decimal"))
}

/// A decimal knob that must be above zero.
fn knob_positive(get: Get, key: &str, default: &str) -> anyhow::Result<Decimal> {
    let v = knob_dec(get, key, default)?;
    if v <= Decimal::ZERO {
        bail!("{key}={v} must be positive");
    }
    Ok(v)
}

/// A whole-number knob; an unparseable value is an error, never the
/// default (`common::config::env_parse` would fall back silently).
fn knob_count<T>(get: Get, key: &str, default: T) -> anyhow::Result<T>
where
    T: FromStr,
    T::Err: Display,
{
    match get(key) {
        None => Ok(default),
        Some(raw) => raw
            .trim()
            .parse()
            .map_err(|e| anyhow!("{key}={raw:?} is not a whole number: {e}")),
    }
}

/// A comma-separated knob, each entry trimmed and blanks skipped. Set to
/// the empty string, it is the empty list.
fn knob_list(get: Get, key: &str, default: &str) -> Vec<String> {
    get(key)
        .unwrap_or_else(|| default.to_string())
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

impl SwingConfig {
    /// Every swing knob from `get` (`Some(raw)` when the key is set; the
    /// scanner's `resolve` precedent), each validated on its own: decimals,
    /// whole numbers and enums that do not parse are errors, never the
    /// default; thresholds that make no sense at zero must be positive (the
    /// corporate-action lookahead may be 0); the cap tiers and setups must
    /// be known names, the setups non-empty and unrepeated; the benchmark an
    /// equity symbol; the shortlist 1..=[`MAX_SWING_SHORTLIST`]. The checks
    /// against the other scan knobs (`IDEA_SCAN_TOP_N`, `IDEA_BARS_LOOKBACK`)
    /// are [`ScanConfig::validate`]'s.
    pub fn resolve(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let get: Get = &get;

        let excluded_cap_tiers: Vec<String> =
            knob_list(get, "IDEA_SWING_EXCLUDED_CAP_TIERS", "nano,micro")
                .into_iter()
                .map(|t| t.to_ascii_lowercase())
                .collect();
        if let Some(t) = excluded_cap_tiers
            .iter()
            .find(|t| !CAP_TIERS.contains(&t.as_str()))
        {
            bail!(
                "IDEA_SWING_EXCLUDED_CAP_TIERS: {t:?} is not a cap tier (expected {})",
                CAP_TIERS.join(", ")
            );
        }
        let asset_classes = knob_list(get, "IDEA_SWING_ASSET_CLASSES", "CS,ADRC,ETF")
            .into_iter()
            .map(|c| c.to_ascii_uppercase())
            .collect();

        let shortlist = knob_count(get, "IDEA_SWING_SHORTLIST", 500usize)?;
        if shortlist == 0 || shortlist > MAX_SWING_SHORTLIST {
            bail!("IDEA_SWING_SHORTLIST ({shortlist}) must be 1..={MAX_SWING_SHORTLIST}");
        }

        let benchmark = get("IDEA_SWING_BENCHMARK")
            .unwrap_or_else(|| "SPY".to_string())
            .trim()
            .to_string();
        if !contracts::registry::is_equity_symbol(&benchmark) {
            bail!("IDEA_SWING_BENCHMARK={benchmark:?} is not an equity symbol");
        }

        let pin_min_sessions = knob_count(get, "IDEA_SWING_PIN_MIN_SESSIONS", 3usize)?;
        if pin_min_sessions == 0 {
            bail!("IDEA_SWING_PIN_MIN_SESSIONS must be at least 1");
        }
        let ca_lookback_days = knob_count(get, "IDEA_SWING_CA_LOOKBACK_DAYS", 30i64)?;
        if ca_lookback_days <= 0 {
            bail!("IDEA_SWING_CA_LOOKBACK_DAYS ({ca_lookback_days}) must be positive");
        }
        let ca_lookahead_days = knob_count(get, "IDEA_SWING_CA_LOOKAHEAD_DAYS", 20i64)?;
        if ca_lookahead_days < 0 {
            bail!("IDEA_SWING_CA_LOOKAHEAD_DAYS ({ca_lookahead_days}) must be 0 or more");
        }

        let setups = match get("IDEA_SWING_SETUPS") {
            None => SetupName::ALL.to_vec(),
            Some(raw) => {
                let mut setups = Vec::new();
                for name in knob_list(get, "IDEA_SWING_SETUPS", "") {
                    let Some(setup) = SetupName::parse(&name) else {
                        bail!(
                            "IDEA_SWING_SETUPS: {name:?} is not a setup (expected {})",
                            SetupName::ALL.map(SetupName::as_str).join(", ")
                        );
                    };
                    if setups.contains(&setup) {
                        bail!("IDEA_SWING_SETUPS: {name:?} is listed twice");
                    }
                    setups.push(setup);
                }
                if setups.is_empty() {
                    bail!("IDEA_SWING_SETUPS={raw:?} arms no setup");
                }
                setups
            }
        };
        let max_per_setup = knob_count(get, "IDEA_SWING_MAX_PER_SETUP", 3usize)?;
        if max_per_setup == 0 {
            bail!("IDEA_SWING_MAX_PER_SETUP must be at least 1");
        }

        let hint = match get("IDEA_SWING_HINT") {
            None => SwingHint::Setup,
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "setup" => SwingHint::Setup,
                "structural" => SwingHint::Structural,
                "off" => SwingHint::Off,
                _ => bail!("IDEA_SWING_HINT={raw:?}: expected setup, structural or off"),
            },
        };

        let redis_url = get("REDIS_URL")
            .unwrap_or_else(|| "redis://redis:6379".to_string())
            .trim()
            .to_string();
        if redis_url.is_empty() {
            bail!("REDIS_URL is empty");
        }

        Ok(Self {
            min_price: knob_positive(get, "IDEA_SWING_MIN_PRICE", "5")?,
            max_abs_change_pct: knob_positive(get, "IDEA_SWING_MAX_ABS_CHANGE_PCT", "12")?,
            min_dollar_volume: knob_positive(get, "IDEA_SWING_MIN_DOLLAR_VOLUME", "20000000")?,
            excluded_cap_tiers,
            asset_classes,
            exclude_sic: knob_list(get, "IDEA_SWING_EXCLUDE_SIC", "6770"),
            shortlist,
            benchmark,
            min_avg_volume_20d: knob_positive(get, "IDEA_SWING_MIN_AVG_VOLUME_20D", "1000000")?,
            max_atr_pct: knob_positive(get, "IDEA_SWING_MAX_ATR_PCT", "10")?,
            max_move_atr: knob_positive(get, "IDEA_SWING_MAX_MOVE_ATR", "3")?,
            max_run_20d_pct: knob_positive(get, "IDEA_SWING_MAX_RUN_20D_PCT", "50")?,
            max_volume_ratio_20: knob_positive(get, "IDEA_SWING_MAX_VOLUME_RATIO_20", "5")?,
            pin_gap_pct: knob_positive(get, "IDEA_SWING_PIN_GAP_PCT", "15")?,
            pin_min_sessions,
            pin_range_pct: knob_positive(get, "IDEA_SWING_PIN_RANGE_PCT", "1.5")?,
            ca_lookback_days,
            ca_lookahead_days,
            level_max_dist_pct: knob_positive(get, "IDEA_SWING_LEVEL_MAX_DIST_PCT", "5")?,
            min_geometry_rr: knob_positive(get, "IDEA_SWING_MIN_GEOMETRY_RR", "1.5")?,
            min_stop_atr: knob_positive(get, "IDEA_SWING_MIN_STOP_ATR", "0.5")?,
            setups,
            max_per_setup,
            hint,
            redis_url,
        })
    }

    /// [`SwingConfig::resolve`] on the process environment.
    pub fn from_env() -> anyhow::Result<Self> {
        Self::resolve(|key| std::env::var(key).ok())
    }

    /// Every knob at its default: what an environment that sets none of
    /// them resolves to. For tests and literals that do not exercise the
    /// swing funnel.
    pub fn defaults() -> Self {
        Self::resolve(|_| None).expect("the swing defaults are valid")
    }
}

/// The context loop.
#[derive(Debug, Clone)]
pub struct ContextConfig {
    pub poll: Duration,
    pub claim_limit: u32,
    pub news_limit: u32,
    /// How far back, in calendar days, a report already out counts as the
    /// symbol's last earnings (read with its post-report news labels).
    pub earnings_lookback_days: i64,
    /// Massive articles read since that report, for their sentiment labels.
    pub report_news_limit: u32,
    pub macro_series: Vec<String>,
    pub macro_observations: u32,
}

/// The process environment as a knob reader, for the `from_env` twins of
/// the pure resolvers.
fn process_env(key: &str) -> Option<String> {
    std::env::var(key).ok()
}

/// A string knob, or `default` when unset (`common::config::env_or` on a
/// reader).
fn or(get: Get, key: &str, default: &str) -> String {
    get(key).unwrap_or_else(|| default.to_string())
}

/// A knob parsed as `T`, or `default` when unset or unparseable: the
/// silent fallback `common::config::env_parse` has always given these
/// (the swing knobs' [`knob_count`] refuses instead).
fn parsed<T: FromStr>(get: Get, key: &str, default: T) -> T {
    get(key).and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// One half of the Alpaca key pair. `IDEA_`-prefixed keys win when the pair is
/// set (both halves), so a host can give idea-scout its own market-data keys
/// without handing `ALPACA_*` to every service there: on the paper host that
/// would arm feed-handlers' stream on the same account and contend for its
/// two market-data connections (BACKLOG F-15). The halves are never mixed:
/// either both come from `IDEA_ALPACA_*` or both from `ALPACA_*`.
fn secret_pair_member(get: Get, key: &str, other: &str) -> anyhow::Result<String> {
    let scoped = |k: &str| get(&format!("IDEA_{k}")).filter(|v| !v.trim().is_empty());
    match (scoped(key), scoped(other)) {
        (Some(v), Some(_)) => Ok(v),
        (Some(_), None) | (None, Some(_)) => {
            bail!("IDEA_{key} and IDEA_{other} must be set together")
        }
        (None, None) => secret(get, key),
    }
}

fn secret(get: Get, key: &str) -> anyhow::Result<String> {
    // `NotPresent` as the cause, so the error reads as it did when this
    // read `std::env::var` itself.
    let v = get(key)
        .ok_or(std::env::VarError::NotPresent)
        .with_context(|| format!("{key} not set"))?;
    if v.trim().is_empty() {
        bail!("{key} is empty");
    }
    Ok(v)
}

fn dec(get: Get, key: &str, default: &str) -> anyhow::Result<Decimal> {
    let raw = or(get, key, default);
    Decimal::from_str(raw.trim()).with_context(|| format!("{key}={raw:?} is not a decimal"))
}

fn ms(get: Get, key: &str, default: u64) -> Duration {
    Duration::from_millis(parsed(get, key, default))
}

/// `VENDOR_HTTP_TIMEOUT_SECS`, shared by the Alpaca and FRED adapters.
fn vendor_timeout(get: Get) -> Duration {
    Duration::from_secs(parsed(get, "VENDOR_HTTP_TIMEOUT_SECS", 30))
}

/// The caps on vendor news text (`IDEA_NEWS_HEADLINE_CHARS`, 200;
/// `IDEA_NEWS_SUMMARY_CHARS`, 600), shared by every adapter that reads news.
pub fn text_limits(get: impl Fn(&str) -> Option<String>) -> TextLimits {
    let get: Get = &get;
    TextLimits {
        headline_chars: parsed(get, "IDEA_NEWS_HEADLINE_CHARS", 200),
        summary_chars: parsed(get, "IDEA_NEWS_SUMMARY_CHARS", 600),
    }
}

/// `ALPACA_DATA_FEED`: `sip` (the default) or `iex`, in any case; anything
/// else is an error.
fn alpaca_feed(get: Get) -> anyhow::Result<Feed> {
    match or(get, "ALPACA_DATA_FEED", "sip")
        .to_ascii_lowercase()
        .as_str()
    {
        "sip" => Ok(Feed::Sip),
        "iex" => Ok(Feed::Iex),
        other => bail!("ALPACA_DATA_FEED={other:?}: expected sip or iex"),
    }
}

/// Every Alpaca field, with the feed resolved by the caller and the trading
/// host's scheme left to it: the scout checks the feed before its token and
/// the scheme last ([`ScoutConfig::resolve`]), [`alpaca_config`] both here.
fn alpaca_fields(get: Get, feed: Feed) -> anyhow::Result<AlpacaConfig> {
    Ok(AlpacaConfig {
        key_id: secret_pair_member(get, "ALPACA_KEY_ID", "ALPACA_SECRET_KEY")?,
        secret_key: secret_pair_member(get, "ALPACA_SECRET_KEY", "ALPACA_KEY_ID")?,
        data_base_url: or(get, "ALPACA_DATA_REST_URL", "https://data.alpaca.markets"),
        trading_base_url: or(
            get,
            "ALPACA_TRADING_REST_URL",
            "https://paper-api.alpaca.markets",
        ),
        feed,
        // Paper is ~200 req/min: one call per 300 ms stays under it.
        min_interval: ms(get, "ALPACA_MIN_INTERVAL_MS", 300),
        timeout: vendor_timeout(get),
        connect_timeout: Duration::from_secs(parsed(get, "VENDOR_CONNECT_TIMEOUT_SECS", 10)),
        text: text_limits(get),
    })
}

/// The scout is a paper-default service like every other: a live trading
/// host is a values-file promotion, and asset lookups are the only
/// trading-host calls it makes (read-only).
fn require_https_trading_host(alpaca: &AlpacaConfig) -> anyhow::Result<()> {
    if !alpaca.trading_base_url.starts_with("https://") {
        bail!("ALPACA_TRADING_REST_URL must be https");
    }
    Ok(())
}

/// The Alpaca adapter's config from `get`: the feed, the key pair
/// (`IDEA_ALPACA_*` when both are set, else `ALPACA_*`, see
/// [`secret_pair_member`]), the data and trading hosts (the trading host
/// must be https), the pacing and timeouts, and [`text_limits`].
pub fn alpaca_config(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<AlpacaConfig> {
    let get: Get = &get;
    let alpaca = alpaca_fields(get, alpaca_feed(get)?)?;
    require_https_trading_host(&alpaca)?;
    Ok(alpaca)
}

/// The Massive adapter's config from `get`: `MASSIVE_API_KEY` (required),
/// `MASSIVE_BASE_URL` (the SDK's host when unset), the pacing, and
/// [`text_limits`].
pub fn massive_config(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<MassiveConfig> {
    let get: Get = &get;
    Ok(MassiveConfig {
        api_key: secret(get, "MASSIVE_API_KEY")?,
        base_url: get("MASSIVE_BASE_URL"),
        // Free plan: 5 a minute (F-50; the paid plan lapsed 2026-12-03). A
        // Monday scan walks back over the weekend, up to four calls.
        min_interval: ms(get, "MASSIVE_MIN_INTERVAL_MS", 12_500),
        text: text_limits(get),
    })
}

/// The Finnhub adapter's config from `get`: `FINNHUB_API_KEY` (required),
/// `FINNHUB_BASE_URL` (the SDK's host when unset), the pacing, and
/// [`text_limits`].
pub fn finnhub_config(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<FinnhubConfig> {
    let get: Get = &get;
    Ok(FinnhubConfig {
        api_key: secret(get, "FINNHUB_API_KEY")?,
        base_url: get("FINNHUB_BASE_URL"),
        // Free tier: 60/min.
        min_interval: ms(get, "FINNHUB_MIN_INTERVAL_MS", 1_100),
        text: text_limits(get),
    })
}

impl ScoutConfig {
    /// `Ok(None)` when the worker is switched off (the base default).
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        Self::resolve(process_env)
    }

    /// The whole scout's config from `get`: `Ok(None)` unless
    /// `IDEA_SCOUT_ENABLED` is true, and then nothing else is read. Built
    /// from the same pieces a dry run uses ([`alpaca_config`],
    /// [`massive_config`], [`finnhub_config`], [`ScanConfig::resolve`]),
    /// plus what only the scout needs: core-api's URL and token, FRED and
    /// the context loop.
    ///
    /// The first error is the one it has always been: the Alpaca feed, then
    /// `BOT_SERVICE_TOKEN`, the Alpaca, Massive, Finnhub and FRED keys, the
    /// scan's knobs, and last the knobs against each other and the trading
    /// host's scheme.
    pub fn resolve(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Option<Self>> {
        let get: Get = &get;
        if !parsed(get, "IDEA_SCOUT_ENABLED", false) {
            return Ok(None);
        }
        let feed = alpaca_feed(get)?;
        let cfg = Self {
            core_api_url: or(get, "CORE_API_URL", "http://core-api:8080")
                .trim_end_matches('/')
                .to_string(),
            service_token: secret(get, "BOT_SERVICE_TOKEN")?,
            alpaca: alpaca_fields(get, feed)?,
            massive: massive_config(get)?,
            finnhub: finnhub_config(get)?,
            fred: FredConfig {
                api_key: secret(get, "FRED_API_KEY")?,
                base_url: get("FRED_BASE_URL"),
                min_interval: ms(get, "FRED_MIN_INTERVAL_MS", 600),
                timeout: vendor_timeout(get),
            },
            scan: ScanConfig::resolve(get)?,
            context: ContextConfig {
                poll: Duration::from_secs(parsed(get, "IDEA_CONTEXT_POLL_SECS", 30)),
                claim_limit: parsed(get, "IDEA_CONTEXT_CLAIM_LIMIT", 5),
                news_limit: parsed(get, "IDEA_NEWS_LIMIT", 8),
                earnings_lookback_days: parsed(get, "IDEA_EARNINGS_LOOKBACK_DAYS", 5),
                report_news_limit: parsed(get, "IDEA_REPORT_NEWS_LIMIT", 20),
                macro_series: or(
                    get,
                    "IDEA_MACRO_SERIES",
                    "DFF,DGS10,DGS2,VIXCLS,CPIAUCSL,UNRATE",
                )
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
                macro_observations: parsed(get, "IDEA_MACRO_OBSERVATIONS", 5),
            },
        };
        cfg.validate()?;
        Ok(Some(cfg))
    }

    fn validate(&self) -> anyhow::Result<()> {
        self.scan.validate()?;
        require_https_trading_host(&self.alpaca)
    }
}

impl ScanConfig {
    /// Every scan knob from `get`, both funnels' (the swing knobs through
    /// [`SwingConfig::resolve`]); it reads no secret. `IDEA_SCAN_AT_ET` and
    /// the decimals refuse a value that does not parse; the whole-number
    /// knobs fall back to their defaults, as they always have. The knobs
    /// are not checked against each other here: that is [`Self::validate`],
    /// which the scout runs once every vendor key has resolved.
    pub fn resolve(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let get: Get = &get;
        let run_at = or(get, "IDEA_SCAN_AT_ET", "17:00");
        Ok(Self {
            run_at_et: NaiveTime::parse_from_str(&run_at, "%H:%M")
                .with_context(|| format!("IDEA_SCAN_AT_ET={run_at:?}: expected HH:MM"))?,
            top_n: parsed(get, "IDEA_SCAN_TOP_N", 5),
            movers_top: parsed(get, "IDEA_SCAN_MOVERS_TOP", 20),
            shortlist: parsed(get, "IDEA_SCAN_SHORTLIST", 40),
            bars_lookback: parsed(get, "IDEA_BARS_LOOKBACK", 80),
            min_price: dec(get, "IDEA_MIN_PRICE", "1")?,
            min_avg_volume_20d: dec(get, "IDEA_MIN_AVG_VOLUME_20D", "500000")?,
            max_spread_bps: dec(get, "IDEA_MAX_SPREAD_BPS", "50")?,
            earnings_blackout_days: parsed(get, "IDEA_EARNINGS_BLACKOUT_DAYS", 2),
            earnings_lookahead_days: parsed(get, "IDEA_EARNINGS_LOOKAHEAD_DAYS", 14),
            news_days_back: parsed(get, "IDEA_NEWS_DAYS_BACK", 7),
            news_min_articles: parsed(get, "IDEA_NEWS_MIN_ARTICLES", 1),
            mover_bonus: dec(get, "IDEA_MOVER_BONUS", "1000")?,
            funnel: Funnel::resolve(get)?,
            swing: SwingConfig::resolve(get)?,
        })
    }

    /// [`ScanConfig::resolve`] on the process environment.
    pub fn from_env() -> anyhow::Result<Self> {
        Self::resolve(process_env)
    }

    /// The scan's knobs against each other, whichever funnel runs (each
    /// swing knob's own checks are [`SwingConfig::resolve`]'s):
    /// `0 < IDEA_SCAN_TOP_N`, at most `IDEA_SCAN_SHORTLIST` and at most
    /// `IDEA_SWING_SHORTLIST`; `IDEA_BARS_LOOKBACK` at the screener's floor,
    /// and at [`SWING_MIN_BARS_LOOKBACK`] when the swing funnel runs; a
    /// positive price floor and spread cap.
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.top_n == 0 || self.shortlist < self.top_n {
            bail!(
                "IDEA_SCAN_SHORTLIST ({}) must be >= IDEA_SCAN_TOP_N ({}) > 0",
                self.shortlist,
                self.top_n
            );
        }
        if self.swing.shortlist < self.top_n {
            bail!(
                "IDEA_SWING_SHORTLIST ({}) must be >= IDEA_SCAN_TOP_N ({})",
                self.swing.shortlist,
                self.top_n
            );
        }
        if (self.bars_lookback as usize) < crate::screener::MIN_BARS_FOR_SIGNALS {
            bail!(
                "IDEA_BARS_LOOKBACK ({}) is below the screener's {}-bar floor",
                self.bars_lookback,
                crate::screener::MIN_BARS_FOR_SIGNALS
            );
        }
        if self.funnel == Funnel::Swing && self.bars_lookback < SWING_MIN_BARS_LOOKBACK {
            bail!(
                "IDEA_BARS_LOOKBACK ({}) is below the swing funnel's {} bars",
                self.bars_lookback,
                SWING_MIN_BARS_LOOKBACK
            );
        }
        if self.min_price <= Decimal::ZERO || self.max_spread_bps <= Decimal::ZERO {
            bail!("IDEA_MIN_PRICE and IDEA_MAX_SPREAD_BPS must be positive");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use rust_decimal_macros::dec;

    use super::*;

    /// A fake environment: exactly `pairs` are set.
    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    fn resolve(pairs: &[(&str, &str)]) -> anyhow::Result<SwingConfig> {
        SwingConfig::resolve(env(pairs))
    }

    /// The error for `key=value` alone, which must name the key.
    fn refused(key: &str, value: &str) -> String {
        let e = match resolve(&[(key, value)]) {
            Ok(c) => panic!("{key}={value:?} resolved to {c:?}"),
            Err(e) => format!("{e:#}"),
        };
        assert!(e.contains(key), "{key}={value:?}: {e}");
        e
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn every_knob_has_the_designs_default() {
        assert_eq!(
            SwingConfig::defaults(),
            SwingConfig {
                min_price: dec!(5),
                max_abs_change_pct: dec!(12),
                min_dollar_volume: dec!(20000000),
                excluded_cap_tiers: strings(&["nano", "micro"]),
                asset_classes: strings(&["CS", "ADRC", "ETF"]),
                exclude_sic: strings(&["6770"]),
                shortlist: 500,
                benchmark: "SPY".into(),
                min_avg_volume_20d: dec!(1000000),
                max_atr_pct: dec!(10),
                max_move_atr: dec!(3),
                max_run_20d_pct: dec!(50),
                max_volume_ratio_20: dec!(5),
                pin_gap_pct: dec!(15),
                pin_min_sessions: 3,
                pin_range_pct: dec!(1.5),
                ca_lookback_days: 30,
                ca_lookahead_days: 20,
                level_max_dist_pct: dec!(5),
                min_geometry_rr: dec!(1.5),
                min_stop_atr: dec!(0.5),
                setups: SetupName::ALL.to_vec(),
                max_per_setup: 3,
                hint: SwingHint::Setup,
                redis_url: "redis://redis:6379".into(),
            }
        );
        assert_eq!(resolve(&[]).unwrap(), SwingConfig::defaults());
    }

    /// Every knob set away from its default, each to a value no other knob
    /// is given, so two keys read the wrong way round cannot pass.
    #[test]
    fn every_knob_is_read_from_its_own_key() {
        let values = [
            ("IDEA_SWING_MIN_PRICE", "7.5"),
            ("IDEA_SWING_MAX_ABS_CHANGE_PCT", " 9 "),
            ("IDEA_SWING_MIN_DOLLAR_VOLUME", "10000000"),
            ("IDEA_SWING_EXCLUDED_CAP_TIERS", "Nano, MICRO ,small"),
            ("IDEA_SWING_ASSET_CLASSES", "cs, adrc"),
            ("IDEA_SWING_EXCLUDE_SIC", "6770,6799"),
            ("IDEA_SWING_SHORTLIST", "450"),
            ("IDEA_SWING_BENCHMARK", " QQQ "),
            ("IDEA_SWING_MIN_AVG_VOLUME_20D", "750000"),
            ("IDEA_SWING_MAX_ATR_PCT", "8"),
            ("IDEA_SWING_MAX_MOVE_ATR", "2.5"),
            ("IDEA_SWING_MAX_RUN_20D_PCT", "40"),
            ("IDEA_SWING_MAX_VOLUME_RATIO_20", "4.5"),
            ("IDEA_SWING_PIN_GAP_PCT", "12"),
            ("IDEA_SWING_PIN_MIN_SESSIONS", "4"),
            ("IDEA_SWING_PIN_RANGE_PCT", "1.25"),
            ("IDEA_SWING_CA_LOOKBACK_DAYS", "45"),
            ("IDEA_SWING_CA_LOOKAHEAD_DAYS", "0"),
            ("IDEA_SWING_LEVEL_MAX_DIST_PCT", "3.5"),
            ("IDEA_SWING_MIN_GEOMETRY_RR", "2"),
            ("IDEA_SWING_MIN_STOP_ATR", "0.75"),
            ("IDEA_SWING_SETUPS", "climax_top, base_break,trend_pullback"),
            ("IDEA_SWING_MAX_PER_SETUP", "6"),
            ("IDEA_SWING_HINT", " Structural "),
            ("REDIS_URL", "redis://cache:6380"),
        ];
        let mut distinct: Vec<String> = values
            .iter()
            .map(|(_, v)| v.trim().to_ascii_lowercase())
            .collect();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), values.len(), "a value two knobs share");
        let c = resolve(&values).unwrap();
        assert_eq!(
            c,
            SwingConfig {
                min_price: dec!(7.5),
                max_abs_change_pct: dec!(9),
                min_dollar_volume: dec!(10000000),
                excluded_cap_tiers: strings(&["nano", "micro", "small"]),
                asset_classes: strings(&["CS", "ADRC"]),
                exclude_sic: strings(&["6770", "6799"]),
                shortlist: 450,
                benchmark: "QQQ".into(),
                min_avg_volume_20d: dec!(750000),
                max_atr_pct: dec!(8),
                max_move_atr: dec!(2.5),
                max_run_20d_pct: dec!(40),
                max_volume_ratio_20: dec!(4.5),
                pin_gap_pct: dec!(12),
                pin_min_sessions: 4,
                pin_range_pct: dec!(1.25),
                ca_lookback_days: 45,
                ca_lookahead_days: 0,
                level_max_dist_pct: dec!(3.5),
                min_geometry_rr: dec!(2),
                min_stop_atr: dec!(0.75),
                setups: vec![
                    SetupName::ClimaxTop,
                    SetupName::BaseBreak,
                    SetupName::TrendPullback
                ],
                max_per_setup: 6,
                hint: SwingHint::Structural,
                redis_url: "redis://cache:6380".into(),
            }
        );
        for (raw, hint) in [
            ("setup", SwingHint::Setup),
            ("structural", SwingHint::Structural),
            ("OFF", SwingHint::Off),
        ] {
            assert_eq!(resolve(&[("IDEA_SWING_HINT", raw)]).unwrap().hint, hint);
        }
    }

    /// A values-only way to stop a rule: the empty list (or only blanks).
    /// The setups are the exception: a funnel with none armed is refused.
    #[test]
    fn an_empty_list_turns_its_rule_off() {
        for value in ["", " , ,"] {
            let c = resolve(&[
                ("IDEA_SWING_EXCLUDED_CAP_TIERS", value),
                ("IDEA_SWING_ASSET_CLASSES", value),
                ("IDEA_SWING_EXCLUDE_SIC", value),
            ])
            .unwrap();
            assert!(c.excluded_cap_tiers.is_empty(), "{value:?}");
            assert!(c.asset_classes.is_empty(), "{value:?}");
            assert!(c.exclude_sic.is_empty(), "{value:?}");
            refused("IDEA_SWING_SETUPS", value);
        }
        // ETFs left out of the kept classes are excluded.
        let c = resolve(&[("IDEA_SWING_ASSET_CLASSES", "CS,ADRC")]).unwrap();
        assert_eq!(c.asset_classes, strings(&["CS", "ADRC"]));
    }

    #[test]
    fn an_unknown_hint_is_refused_not_defaulted() {
        for value in ["setups", "", "long", "none"] {
            refused("IDEA_SWING_HINT", value);
        }
    }

    const DECIMALS: [&str; 13] = [
        "IDEA_SWING_MIN_PRICE",
        "IDEA_SWING_MAX_ABS_CHANGE_PCT",
        "IDEA_SWING_MIN_DOLLAR_VOLUME",
        "IDEA_SWING_MIN_AVG_VOLUME_20D",
        "IDEA_SWING_MAX_ATR_PCT",
        "IDEA_SWING_MAX_MOVE_ATR",
        "IDEA_SWING_MAX_RUN_20D_PCT",
        "IDEA_SWING_MAX_VOLUME_RATIO_20",
        "IDEA_SWING_PIN_GAP_PCT",
        "IDEA_SWING_PIN_RANGE_PCT",
        "IDEA_SWING_LEVEL_MAX_DIST_PCT",
        "IDEA_SWING_MIN_GEOMETRY_RR",
        "IDEA_SWING_MIN_STOP_ATR",
    ];

    #[test]
    fn a_bad_decimal_is_refused_not_defaulted() {
        for key in DECIMALS {
            for value in ["five", "", "5%", "1,5"] {
                let e = refused(key, value);
                assert!(e.contains("not a decimal"), "{key}={value:?}: {e}");
            }
            for value in ["0", "-1", "0.0"] {
                let e = refused(key, value);
                assert!(e.contains("positive"), "{key}={value:?}: {e}");
            }
            assert!(resolve(&[(key, "0.01")]).is_ok(), "{key}");
        }
    }

    #[test]
    fn a_bad_count_is_refused_not_defaulted() {
        for key in [
            "IDEA_SWING_SHORTLIST",
            "IDEA_SWING_PIN_MIN_SESSIONS",
            "IDEA_SWING_MAX_PER_SETUP",
            "IDEA_SWING_CA_LOOKBACK_DAYS",
            "IDEA_SWING_CA_LOOKAHEAD_DAYS",
        ] {
            for value in ["three", "", "1.5", "2 days"] {
                let e = refused(key, value);
                assert!(e.contains("not a whole number"), "{key}={value:?}: {e}");
            }
            refused(key, "-1");
        }
        // Zero makes no sense for these; the lookahead may be 0 (off).
        for key in [
            "IDEA_SWING_SHORTLIST",
            "IDEA_SWING_PIN_MIN_SESSIONS",
            "IDEA_SWING_MAX_PER_SETUP",
            "IDEA_SWING_CA_LOOKBACK_DAYS",
        ] {
            refused(key, "0");
        }
        let c = resolve(&[("IDEA_SWING_CA_LOOKAHEAD_DAYS", "0")]).unwrap();
        assert_eq!(c.ca_lookahead_days, 0);
    }

    #[test]
    fn the_shortlist_is_at_most_500() {
        let c = resolve(&[("IDEA_SWING_SHORTLIST", "500")]).unwrap();
        assert_eq!(c.shortlist, MAX_SWING_SHORTLIST);
        refused("IDEA_SWING_SHORTLIST", "501");
    }

    #[test]
    fn an_unknown_cap_tier_is_refused() {
        let e = refused("IDEA_SWING_EXCLUDED_CAP_TIERS", "nano,tiny");
        assert!(e.contains("\"tiny\""), "{e}");
        refused("IDEA_SWING_EXCLUDED_CAP_TIERS", "mega");
        let c = resolve(&[(
            "IDEA_SWING_EXCLUDED_CAP_TIERS",
            "large,mid,small,micro,nano",
        )]);
        assert_eq!(c.unwrap().excluded_cap_tiers.len(), 5);
    }

    #[test]
    fn the_setups_are_known_names_armed_once_in_the_order_given() {
        let e = refused("IDEA_SWING_SETUPS", "trend_pullback,breakout");
        assert!(e.contains("\"breakout\""), "{e}");
        refused("IDEA_SWING_SETUPS", "Trend_Pullback");
        let e = refused("IDEA_SWING_SETUPS", "base_break,climax_top,base_break");
        assert!(e.contains("twice"), "{e}");
        let c = resolve(&[("IDEA_SWING_SETUPS", "rally_to_resistance")]).unwrap();
        assert_eq!(c.setups, [SetupName::RallyToResistance]);
        let all = SetupName::ALL.map(SetupName::as_str).join(",");
        let c = resolve(&[("IDEA_SWING_SETUPS", all.as_str())]).unwrap();
        assert_eq!(c.setups, SetupName::ALL);
    }

    #[test]
    fn the_benchmark_is_an_equity_symbol() {
        for value in ["spy", "", "BTC-USD", "SPY.", "SPY1"] {
            refused("IDEA_SWING_BENCHMARK", value);
        }
        let c = resolve(&[("IDEA_SWING_BENCHMARK", "BRK.B")]).unwrap();
        assert_eq!(c.benchmark, "BRK.B");
    }

    #[test]
    fn an_empty_redis_url_is_refused() {
        refused("REDIS_URL", " ");
    }

    #[test]
    fn the_funnel_is_movers_unless_set_and_refuses_a_misspelling() {
        assert_eq!(Funnel::resolve(env(&[])).unwrap(), Funnel::Movers);
        for (raw, funnel) in [
            ("movers", Funnel::Movers),
            ("swing", Funnel::Swing),
            (" Swing ", Funnel::Swing),
        ] {
            let got = Funnel::resolve(env(&[("IDEA_SCAN_FUNNEL", raw)])).unwrap();
            assert_eq!(got, funnel, "{raw:?}");
        }
        for raw in ["swnig", "", "swing_v1", "both"] {
            let e = Funnel::resolve(env(&[("IDEA_SCAN_FUNNEL", raw)])).unwrap_err();
            assert!(e.to_string().contains("IDEA_SCAN_FUNNEL"), "{e}");
        }
        assert_eq!(Funnel::Movers.version(), "movers_v1");
        assert_eq!(Funnel::Swing.version(), "swing_v1");
    }

    fn scan(funnel: Funnel) -> ScanConfig {
        ScanConfig {
            run_at_et: NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
            top_n: 5,
            movers_top: 20,
            shortlist: 40,
            bars_lookback: 80,
            min_price: dec!(1),
            min_avg_volume_20d: dec!(500000),
            max_spread_bps: dec!(50),
            earnings_blackout_days: 2,
            earnings_lookahead_days: 14,
            news_days_back: 7,
            news_min_articles: 1,
            mover_bonus: dec!(1000),
            funnel,
            swing: SwingConfig::defaults(),
        }
    }

    #[test]
    fn the_defaults_validate_for_either_funnel() {
        scan(Funnel::Movers).validate().unwrap();
        scan(Funnel::Swing).validate().unwrap();
    }

    /// `IDEA_SCAN_TOP_N <= IDEA_SWING_SHORTLIST`, whichever funnel runs.
    #[test]
    fn the_swing_shortlist_holds_at_least_top_n() {
        for funnel in [Funnel::Movers, Funnel::Swing] {
            let mut c = scan(funnel);
            c.swing = resolve(&[("IDEA_SWING_SHORTLIST", "4")]).unwrap();
            let e = c.validate().unwrap_err().to_string();
            assert!(e.contains("IDEA_SWING_SHORTLIST"), "{e}");
            c.swing.shortlist = 5;
            c.validate().unwrap();
        }
    }

    /// The swing funnel's 60-session return and SMA50 slope need 61 bars;
    /// the movers funnel needs only the screener's 55.
    #[test]
    fn the_swing_funnel_needs_61_bars() {
        let mut swing = scan(Funnel::Swing);
        swing.bars_lookback = 60;
        let e = swing.validate().unwrap_err().to_string();
        assert!(e.contains("IDEA_BARS_LOOKBACK"), "{e}");
        swing.bars_lookback = 61;
        swing.validate().unwrap();

        let mut movers = scan(Funnel::Movers);
        movers.bars_lookback = 60;
        movers.validate().unwrap();
        movers.bars_lookback = 54;
        movers.validate().unwrap_err();
    }

    /// The keys only the scout itself reads: its switch, core-api's URL and
    /// token, and FRED's (slice 3's dry run reads none of them).
    const SCOUT_ONLY: [&str; 6] = [
        "IDEA_SCOUT_ENABLED",
        "CORE_API_URL",
        "BOT_SERVICE_TOKEN",
        "FRED_API_KEY",
        "FRED_BASE_URL",
        "FRED_MIN_INTERVAL_MS",
    ];

    /// The four secrets the harness's idea-scout mode gives the dry run.
    const DRY_RUN_KEYS: [(&str, &str); 4] = [
        ("MASSIVE_API_KEY", "massive-key"),
        ("FINNHUB_API_KEY", "finnhub-key"),
        ("IDEA_ALPACA_KEY_ID", "idea-key-id"),
        ("IDEA_ALPACA_SECRET_KEY", "idea-secret"),
    ];

    /// The dry-run keys plus the scout's own: everything the scout needs.
    fn scout_keys() -> Vec<(&'static str, &'static str)> {
        let mut pairs = DRY_RUN_KEYS.to_vec();
        pairs.extend([
            ("IDEA_SCOUT_ENABLED", "true"),
            ("BOT_SERVICE_TOKEN", "token"),
            ("FRED_API_KEY", "fred-key"),
        ]);
        pairs
    }

    /// `env(pairs)`, but asking it for a [`SCOUT_ONLY`] key or any `FRED_*`
    /// panics.
    fn dry_run_env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let set = env(pairs);
        move |key| {
            assert!(
                !SCOUT_ONLY.contains(&key) && !key.starts_with("FRED_"),
                "a dry-run piece read {key}"
            );
            set(key)
        }
    }

    #[test]
    fn the_dry_run_pieces_never_read_the_scouts_own_keys() {
        let get = dry_run_env(&DRY_RUN_KEYS);
        let alpaca = alpaca_config(&get).unwrap();
        assert_eq!(
            (alpaca.key_id.as_str(), alpaca.secret_key.as_str()),
            ("idea-key-id", "idea-secret")
        );
        assert_eq!(massive_config(&get).unwrap().api_key, "massive-key");
        // Unset, the pacing keeps to the free plan's 5 calls a minute (F-50).
        let gap = massive_config(&get).unwrap().min_interval;
        assert!(gap * 5 > std::time::Duration::from_secs(60), "{gap:?}");
        assert_eq!(finnhub_config(&get).unwrap().api_key, "finnhub-key");
        assert_eq!(text_limits(&get).headline_chars, 200);
        let scan = ScanConfig::resolve(&get).unwrap();
        scan.validate().unwrap();
        ScanConfig {
            funnel: Funnel::Swing,
            ..scan
        }
        .validate()
        .unwrap();

        // The scout's own loader reads every one of them, so the guard
        // above is not a list of keys nobody reads.
        let asked = std::cell::RefCell::new(std::collections::BTreeSet::new());
        let set = env(&scout_keys());
        ScoutConfig::resolve(|key| {
            asked.borrow_mut().insert(key.to_string());
            set(key)
        })
        .unwrap()
        .unwrap();
        for key in SCOUT_ONLY {
            assert!(asked.borrow().contains(key), "{key}");
        }
    }

    /// The scout's config is the dry run's pieces, each resolved from the
    /// same keys, plus its own.
    #[test]
    fn the_scout_is_the_dry_run_pieces_and_its_own_keys() {
        let mut pairs = scout_keys();
        pairs.extend([
            ("CORE_API_URL", "http://core:9090/"),
            ("ALPACA_DATA_FEED", "IEX"),
            ("ALPACA_MIN_INTERVAL_MS", "400"),
            ("MASSIVE_BASE_URL", "https://massive.test"),
            ("FINNHUB_MIN_INTERVAL_MS", "1200"),
            ("IDEA_NEWS_HEADLINE_CHARS", "150"),
            ("IDEA_SCAN_AT_ET", "08:30"),
            ("IDEA_SCAN_FUNNEL", "swing"),
            ("IDEA_MIN_PRICE", "2.5"),
            ("IDEA_SWING_SHORTLIST", "250"),
            ("FRED_MIN_INTERVAL_MS", "700"),
        ]);
        let cfg = ScoutConfig::resolve(env(&pairs)).unwrap().unwrap();
        let debug = |v: &dyn std::fmt::Debug| format!("{v:?}");
        let get = env(&pairs);
        assert_eq!(debug(&cfg.alpaca), debug(&alpaca_config(&get).unwrap()));
        assert_eq!(debug(&cfg.massive), debug(&massive_config(&get).unwrap()));
        assert_eq!(debug(&cfg.finnhub), debug(&finnhub_config(&get).unwrap()));
        assert_eq!(debug(&cfg.scan), debug(&ScanConfig::resolve(&get).unwrap()));

        // Each value from its key, not its default.
        assert_eq!(cfg.core_api_url, "http://core:9090");
        assert_eq!(cfg.service_token, "token");
        assert_eq!(cfg.alpaca.feed, Feed::Iex);
        assert_eq!(cfg.alpaca.min_interval, Duration::from_millis(400));
        assert_eq!(cfg.alpaca.text, text_limits(&get));
        assert_eq!(cfg.massive.text.headline_chars, 150);
        assert_eq!(
            cfg.massive.base_url.as_deref(),
            Some("https://massive.test")
        );
        assert_eq!(cfg.finnhub.min_interval, Duration::from_millis(1200));
        assert_eq!(cfg.fred.api_key, "fred-key");
        assert_eq!(cfg.fred.min_interval, Duration::from_millis(700));
        assert_eq!(
            cfg.scan.run_at_et,
            NaiveTime::from_hms_opt(8, 30, 0).unwrap()
        );
        assert_eq!(cfg.scan.funnel, Funnel::Swing);
        assert_eq!(cfg.scan.min_price, dec!(2.5));
        assert_eq!(cfg.scan.swing.shortlist, 250);
    }

    fn scout_error(pairs: &[(&str, &str)]) -> String {
        match ScoutConfig::resolve(env(pairs)) {
            Ok(c) => panic!("resolved to {c:?}"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn the_scout_fails_in_the_order_it_always_has() {
        // Switched off: nothing else is read.
        let off = |key: &str| {
            assert_eq!(key, "IDEA_SCOUT_ENABLED");
            None
        };
        assert!(ScoutConfig::resolve(off).unwrap().is_none());

        // Each key missing in turn, core-api's token first.
        let mut pairs = vec![("IDEA_SCOUT_ENABLED", "true")];
        for (key, value) in [
            ("BOT_SERVICE_TOKEN", "token"),
            ("ALPACA_KEY_ID", "key-id"),
            ("ALPACA_SECRET_KEY", "secret"),
            ("MASSIVE_API_KEY", "massive-key"),
            ("FINNHUB_API_KEY", "finnhub-key"),
            ("FRED_API_KEY", "fred-key"),
        ] {
            assert_eq!(scout_error(&pairs), format!("{key} not set"));
            pairs.push((key, value));
        }
        assert!(ScoutConfig::resolve(env(&pairs)).unwrap().is_some());

        let with = |extra: &[(&'static str, &'static str)]| {
            let mut all = pairs.clone();
            all.extend_from_slice(extra);
            all
        };
        // A bad feed has always come before the token.
        let e = scout_error(&[("IDEA_SCOUT_ENABLED", "true"), ("ALPACA_DATA_FEED", "otc")]);
        assert!(e.contains("ALPACA_DATA_FEED"), "{e}");
        // The scan's knobs come after every key...
        let mut no_fred = with(&[("IDEA_SCAN_AT_ET", "noon")]);
        no_fred.retain(|(k, _)| *k != "FRED_API_KEY");
        assert_eq!(scout_error(&no_fred), "FRED_API_KEY not set");
        let e = scout_error(&with(&[("IDEA_SCAN_AT_ET", "noon")]));
        assert!(e.contains("IDEA_SCAN_AT_ET"), "{e}");
        // ...then the knobs against each other, then the trading host.
        let http = ("ALPACA_TRADING_REST_URL", "http://paper-api.alpaca.markets");
        let e = scout_error(&with(&[http, ("IDEA_SCAN_TOP_N", "0")]));
        assert!(e.contains("IDEA_SCAN_SHORTLIST"), "{e}");
        assert_eq!(
            scout_error(&with(&[http])),
            "ALPACA_TRADING_REST_URL must be https"
        );
        // The dry run's Alpaca piece refuses that host on its own.
        let e = alpaca_config(env(&with(&[http]))).unwrap_err();
        assert_eq!(e.to_string(), "ALPACA_TRADING_REST_URL must be https");
    }

    /// `IDEA_ALPACA_*` wins only as a pair; one half alone is refused, and
    /// a blank pair falls back to `ALPACA_*`.
    #[test]
    fn the_alpaca_pair_is_never_mixed() {
        let plain = [("ALPACA_KEY_ID", "key-id"), ("ALPACA_SECRET_KEY", "secret")];
        let c = alpaca_config(env(&plain)).unwrap();
        assert_eq!(
            (c.key_id.as_str(), c.secret_key.as_str()),
            ("key-id", "secret")
        );
        let mut half = plain.to_vec();
        half.push(("IDEA_ALPACA_KEY_ID", "idea-key-id"));
        let e = alpaca_config(env(&half)).unwrap_err().to_string();
        assert!(e.contains("must be set together"), "{e}");
        let mut blank = plain.to_vec();
        blank.extend([("IDEA_ALPACA_KEY_ID", " "), ("IDEA_ALPACA_SECRET_KEY", "")]);
        let c = alpaca_config(env(&blank)).unwrap();
        assert_eq!(
            (c.key_id.as_str(), c.secret_key.as_str()),
            ("key-id", "secret")
        );
    }
}
