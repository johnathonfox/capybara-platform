//! The dry run itself (F-44 D slice 3; the plan's decisions 4, 5, 9, 10 and
//! 12 to 14): both funnels on every session in a range, each through a
//! [`View`] of that session, `--twice`'s second pass right after the first;
//! then the forward bars, the split checks and the run line. Each line goes
//! to the caller as soon as it is made (the binary prints it).
//!
//! Its config is read only through the pieces a scan reads
//! ([`load_config`]): never the scout's switch, core-api's URL or token, or
//! FRED's keys. It holds no position (decision 4) and posts nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::str::FromStr;
use std::time::{Duration as StdDuration, Instant};

use anyhow::Context;
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, Utc, Weekday};
use rust_decimal::Decimal;
use serde_json::{json, Value};

use context_sources::alpaca::AlpacaConfig;
use context_sources::finnhub::FinnhubConfig;
use context_sources::massive::MassiveConfig;
use context_sources::{DailyBar, SourceResult};
use contracts::idea_ops::{drop_reason as dr, funnel, scan_failure, scan_source, ScanFailure};

use crate::config::{
    alpaca_config, finnhub_config, massive_config, Funnel, ScanConfig, SwingConfig, SwingHint,
};
use crate::core_api::CandidatesReq;
use crate::scan::{self, ScanError, PREV_SESSION_LOOKBACK_DAYS};
use crate::status;
use crate::swing::{self, stage2::ca_query_window};
use crate::universe::Drops;

use super::lines::{
    Calls, Explain, Fate, ForwardBar, ForwardLine, Line, RunLine, SessionLine, SplitCheckLine,
    TodayInputs, Twice,
};
use super::replay::{add_calls, listed_ahead, Finished, Memo, ScanTime, Split, Vendors, View};

/// The movers walk runs this many times `IDEA_SCAN_TOP_N` deep (decision
/// 9): its first `top_n` are the live walk's, and the rest give G0 the
/// order to align a stored set against.
pub const MOVERS_WALK_FACTOR: usize = 3;

/// A funnel's tries on a session: the first and two more after a vendor
/// failure (the scout's own `MAX_SCAN_ATTEMPTS`).
pub const ATTEMPTS: u32 = 3;

/// The regular session's close, New York: a scan at or after it scans that
/// day's session (the scout's own `us_close`, `main.rs`). A market fact, not
/// configuration.
pub const US_CLOSE_ET: NaiveTime = match NaiveTime::from_hms_opt(16, 0, 0) {
    Some(t) => t,
    None => panic!("not a time"),
};

/// Sessions of grouped bars after each session, for G4 (decision 14).
pub const FORWARD_SESSIONS: usize = 5;

/// How far past `--to` the forward bars are read (and never past
/// yesterday).
pub const FORWARD_DAYS_PAST_TO: i64 = 10;

/// The movers funnel's stage-1 drops (`universe::shortlist`); every later
/// one is a session line's `post_shortlist_drops`.
const MOVERS_STAGE1: &[&str] = &[
    dr::NOT_EQUITY_SYMBOL,
    dr::HELD,
    dr::PRICE_BELOW_FLOOR,
    dr::NO_PREVIOUS_CLOSE,
    dr::BELOW_SHORTLIST,
];

/// The swing funnel's stage-1 drops (`swing::stage1`).
const SWING_STAGE1: &[&str] = &[
    dr::NOT_EQUITY_SYMBOL,
    dr::HELD,
    dr::PRICE_BELOW_FLOOR,
    dr::NO_PREVIOUS_CLOSE,
    dr::MOVE_TOO_EXTENDED,
    dr::DOLLAR_VOLUME_BELOW_FLOOR,
    dr::NOT_TRADABLE_AT_BROKER,
    dr::CAP_TIER_EXCLUDED,
    dr::ASSET_CLASS_EXCLUDED,
    dr::BLANK_CHECK,
    dr::BELOW_SHORTLIST,
];

// ---------- config and arguments ----------

/// What the dry run reads from its environment: the scan's knobs and the
/// three vendors' configs. The facts hash's address is the swing knobs'
/// `REDIS_URL`.
#[derive(Debug, Clone)]
pub struct DryRunConfig {
    pub scan: ScanConfig,
    pub alpaca: AlpacaConfig,
    pub massive: MassiveConfig,
    pub finnhub: FinnhubConfig,
}

/// The dry run's config from `get` (`Some(raw)` when a key is set), through
/// the pieces the scout's own loader is built from (`ScanConfig::resolve`,
/// `alpaca_config`, `massive_config`, `finnhub_config`), so it reads what a
/// scan reads and nothing the scout alone needs: never `IDEA_SCOUT_ENABLED`,
/// `CORE_API_URL`, `BOT_SERVICE_TOKEN` or `FRED_*` (the design's rule for
/// this tool).
///
/// The scan's knobs are checked against each other as the swing funnel's
/// would be, whatever `IDEA_SCAN_FUNNEL` says: the paper host's says
/// `movers`, and the run runs both.
pub fn load_config(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<DryRunConfig> {
    let scan = ScanConfig::resolve(&get)?;
    ScanConfig {
        funnel: Funnel::Swing,
        ..scan.clone()
    }
    .validate()
    .context("the scan's knobs, checked as the swing funnel's")?;
    let alpaca = alpaca_config(&get)
        .context("Alpaca (IDEA_ALPACA_KEY_ID and IDEA_ALPACA_SECRET_KEY, else ALPACA_*)")?;
    let massive = massive_config(&get).context("Massive")?;
    let finnhub = finnhub_config(&get).context("Finnhub")?;
    Ok(DryRunConfig {
        scan,
        alpaca,
        massive,
        finnhub,
    })
}

/// One `--explain` request (decision 13): a symbol on one session, or on
/// every session (`*:SYMBOL`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExplainPair {
    /// `None`: every session.
    pub session: Option<NaiveDate>,
    pub symbol: String,
}

impl FromStr for ExplainPair {
    type Err = String;

    /// `2026-10-02:CTVA` or `*:CTVA`.
    fn from_str(s: &str) -> Result<Self, String> {
        let (session, symbol) = s
            .split_once(':')
            .ok_or_else(|| format!("{s:?}: expected SESSION:SYMBOL or *:SYMBOL"))?;
        let symbol = symbol.trim();
        if symbol.is_empty() || symbol.contains(':') {
            return Err(format!("{s:?}: expected one symbol after the colon"));
        }
        let session = match session.trim() {
            "*" => None,
            day => Some(
                day.parse()
                    .map_err(|e| format!("{s:?}: {day:?} is not a date: {e}"))?,
            ),
        };
        Ok(Self {
            session,
            symbol: symbol.to_string(),
        })
    }
}

/// What to run.
#[derive(Debug, Clone)]
pub struct RunArgs {
    /// The first weekday tried as a session.
    pub from: NaiveDate,
    /// The last.
    pub to: NaiveDate,
    /// Run each funnel's scan again from what the first saw (decision 10).
    pub twice: bool,
    pub explain: Vec<ExplainPair>,
}

/// What the run takes from the clock, passed in so a test can pin it.
#[derive(Debug, Clone)]
pub struct Clock {
    /// When the run started: no news read ends after it.
    pub started: DateTime<Utc>,
    /// Its New York date: the day the vendors' bars are split-adjusted to,
    /// and the day after the last a forward bar is read for.
    pub today: NaiveDate,
    /// The wait before a failed funnel's next try.
    pub retry_delay: StdDuration,
}

// ---------- dates ----------

fn is_weekday(d: NaiveDate) -> bool {
    !matches!(d.weekday(), Weekday::Sat | Weekday::Sun)
}

/// The first weekday after `d`.
pub fn next_weekday(d: NaiveDate) -> NaiveDate {
    let mut day = d + Duration::days(1);
    while !is_weekday(day) {
        day += Duration::days(1);
    }
    day
}

/// Every weekday from `from` to `to`, both included; none when `from` is
/// later.
fn weekdays(from: NaiveDate, to: NaiveDate) -> Vec<NaiveDate> {
    from.iter_days()
        .take_while(|d| *d <= to)
        .filter(|d| is_weekday(*d))
        .collect()
}

/// Decision 5, as the scout's own `scan_as_of` (`main.rs`) has it: the live
/// scan of `session` ran at `IDEA_SCAN_AT_ET`, New York, on the first
/// weekday after it (08:30 on the paper host), or, at a time at or after the
/// close ([`US_CLOSE_ET`]; the code default, 17:00), on the session's own
/// day. That instant is the scan's `now` (the one the scout itself would
/// use: `status::slot`). Its news reads end there, or at the run's own
/// start when that instant is still ahead.
pub fn scan_time(
    session: NaiveDate,
    cfg: &ScanConfig,
    started: DateTime<Utc>,
) -> anyhow::Result<ScanTime> {
    let scan_day = if cfg.run_at_et >= US_CLOSE_ET {
        session
    } else {
        next_weekday(session)
    };
    let now = status::slot(scan_day, cfg.run_at_et)
        .with_context(|| format!("{scan_day} {} is no New York instant", cfg.run_at_et))?;
    Ok(ScanTime {
        session,
        scan_day,
        now,
        news_until: now.min(started),
    })
}

// ---------- one funnel on one session ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Which {
    Movers,
    Swing,
}

impl Which {
    fn version(self) -> &'static str {
        match self {
            Which::Movers => funnel::MOVERS_V1,
            Which::Swing => funnel::SWING_V1,
        }
    }

    fn stage1(self) -> &'static [&'static str] {
        match self {
            Which::Movers => MOVERS_STAGE1,
            Which::Swing => SWING_STAGE1,
        }
    }
}

type Scanned = Result<(CandidatesReq, Drops), ScanError>;

/// One scan of `at.session` by `which`, every source through `view`, with
/// no position held (decision 4).
async fn scan_with<V: Vendors>(
    which: Which,
    view: &View<'_, V>,
    at: &ScanTime,
    cfg: &ScanConfig,
) -> Scanned {
    let held = HashSet::new();
    match which {
        Which::Movers => {
            scan::run_with_ledger(
                at.session, at.now, &held, view, view, view, view, view, view, cfg,
            )
            .await
        }
        Which::Swing => {
            swing::run_with_ledger(
                at.session, at.now, &held, view, view, view, view, view, view, view, view, cfg,
            )
            .await
        }
    }
}

/// A funnel's first pass on a session: its last try, what that try saw,
/// and what every try cost.
struct FirstPass {
    result: Scanned,
    seen: Finished,
    /// Every try's reads.
    calls: Calls,
    /// Every try's seconds, the waits between them included.
    secs: f64,
}

/// `which` on `at.session`, tried up to [`ATTEMPTS`] times while a vendor
/// fails, `delay` apart. A missing session is not retried: the memo would
/// answer it the same.
async fn first_pass<V: Vendors>(
    memo: &Memo<'_, V>,
    which: Which,
    at: ScanTime,
    cfg: &ScanConfig,
    delay: StdDuration,
) -> FirstPass {
    let started = Instant::now();
    let mut calls = Calls::default();
    let mut attempt = 1;
    loop {
        let view = View::record(memo, at);
        let result = scan_with(which, &view, &at, cfg).await;
        let seen = view.finish();
        add_calls(&mut calls, seen.calls);
        match &result {
            Err(ScanError::Source(e)) if attempt < ATTEMPTS => {
                tracing::warn!(
                    session = %at.session,
                    funnel = which.version(),
                    attempt,
                    error = %e,
                    "dry run: the scan failed; trying again"
                );
                attempt += 1;
                tokio::time::sleep(delay).await;
            }
            _ => {
                return FirstPass {
                    result,
                    seen,
                    calls,
                    secs: started.elapsed().as_secs_f64(),
                }
            }
        }
    }
}

/// Why a scan failed, as the scout reports it (`status::failure_of`). A
/// missing previous session is Massive's not-found: its grouped bars had
/// none.
fn failure(e: &ScanError) -> ScanFailure {
    match e {
        ScanError::NoSession(_) => ScanFailure {
            source: scan_source::MASSIVE.into(),
            kind: scan_failure::NOT_FOUND.into(),
            status: None,
        },
        ScanError::Source(s) => status::failure_of(&anyhow::Error::new(s.clone())),
    }
}

/// Decision 13: what became of `symbol` in one scan.
fn explain_one(
    symbol: &str,
    req: &CandidatesReq,
    drops: &Drops,
    grouped: Option<&[DailyBar]>,
) -> Explain {
    let reasons: Vec<String> = drops
        .explain(symbol)
        .into_iter()
        .map(str::to_string)
        .collect();
    if let Some(i) = req.candidates.iter().position(|c| c.symbol == symbol) {
        return Explain {
            fate: Fate::Candidate,
            reasons,
            rank: Some(i + 1),
        };
    }
    let fate = if !reasons.is_empty() {
        Fate::Dropped
    } else if grouped.is_some_and(|rows| rows.iter().any(|b| b.symbol == symbol)) {
        Fate::NotReached
    } else {
        Fate::NotInSession
    };
    Explain {
        fate,
        reasons,
        rank: None,
    }
}

/// The session line of `which`'s first pass on `at.session`; `None` when
/// the scan resolved to another session (then it is not this session's).
/// `swing` gives the corporate-action windows its listed-ahead actions are
/// dated in.
#[allow(clippy::too_many_arguments)]
fn session_line(
    which: Which,
    at: &ScanTime,
    top_n: usize,
    walk_top_n: usize,
    first: &FirstPass,
    grouped: Option<&[DailyBar]>,
    explain: &BTreeSet<String>,
    swing: &SwingConfig,
) -> anyhow::Result<Option<SessionLine>> {
    let (req, error, explained, later) = match &first.result {
        Ok((req, _)) if req.scan_date != at.session => return Ok(None),
        Ok((req, drops)) => (
            Some(serde_json::to_value(req).context("a request as JSON")?),
            None,
            explain
                .iter()
                .map(|s| (s.clone(), explain_one(s, req, drops, grouped)))
                .collect(),
            drops
                .trace()
                .iter()
                .filter(|(_, r)| !which.stage1().contains(r))
                .map(|(s, r)| (s.clone(), r.to_string()))
                .collect(),
        ),
        Err(e) => (None, Some(failure(e)), BTreeMap::new(), Vec::new()),
    };
    Ok(Some(SessionLine {
        session: at.session,
        scan_day: at.scan_day,
        now: at.now,
        funnel: which.version().to_string(),
        walk_top_n,
        top_n,
        req,
        error,
        explain: explained,
        post_shortlist_drops: later,
        movers: match which {
            Which::Movers => first.seen.movers.clone(),
            Which::Swing => None,
        },
        splits_undone: first.seen.splits_undone.clone(),
        ca_hindsight_excluded: match which {
            Which::Movers => None,
            Which::Swing => first.seen.ca_hindsight_excluded,
        },
        ca_listed_ahead: match (which, &first.result, &first.seen.ca_left_out) {
            (Which::Swing, Ok((req, _)), Some(left_out)) => {
                let symbols: Vec<String> =
                    req.candidates.iter().map(|c| c.symbol.clone()).collect();
                Some(listed_ahead(left_out, &symbols, at.session, swing))
            }
            _ => None,
        },
        calls: first.calls,
        secs: first.secs,
    }))
}

/// A drops ledger as `--twice` compares it: the counts, and each symbol's
/// reasons in the order recorded. Not the interleaving across symbols: the
/// movers funnel records stage 1 in the order the vendor sent the rows, and
/// pass 2 sends them reversed on purpose, so only an order that changes
/// what a symbol was dropped for, or a count, is a difference.
fn ledger(d: &Drops) -> (&BTreeMap<String, i64>, BTreeMap<&str, Vec<&'static str>>) {
    let mut by_symbol: BTreeMap<&str, Vec<&'static str>> = BTreeMap::new();
    for (symbol, reason) in d.trace() {
        by_symbol.entry(symbol.as_str()).or_default().push(reason);
    }
    (d.counts(), by_symbol)
}

/// Whether two scans of one session came out the same: the request's bytes
/// and the ledger ([`ledger`]), or the same failure.
fn same(a: &Scanned, b: &Scanned) -> bool {
    match (a, b) {
        (Ok((ra, da)), Ok((rb, db))) => {
            let bytes = |r: &CandidatesReq| serde_json::to_vec(r).ok();
            bytes(ra).is_some() && bytes(ra) == bytes(rb) && ledger(da) == ledger(db)
        }
        (Err(ea), Err(eb)) => failure(ea) == failure(eb),
        _ => false,
    }
}

// ---------- the forward bars and the split checks ----------

/// One cached grouped day, for a few symbols.
struct Day {
    /// The day had rows: a session (else a holiday or a weekend).
    session: bool,
    rows: HashMap<String, DailyBar>,
}

/// Every grouped day the run read, kept for `symbols` only and AS FETCHED:
/// one basis across a window, so no split is undone (decision 7). A
/// repeated row is read as stage 1 reads one: the most volume, then the
/// highest close. A day the run never read (or could not) is absent.
fn days<V: Vendors>(memo: &Memo<'_, V>, symbols: &BTreeSet<String>) -> BTreeMap<NaiveDate, Day> {
    memo.grouped_days()
        .into_iter()
        .filter_map(|day| {
            let all = memo.cached_grouped(day)?;
            let mut rows: HashMap<String, DailyBar> = HashMap::new();
            for b in all.iter().filter(|b| symbols.contains(&b.symbol)) {
                rows.entry(b.symbol.clone())
                    .and_modify(|kept| {
                        if (b.volume, b.close) > (kept.volume, kept.close) {
                            *kept = b.clone();
                        }
                    })
                    .or_insert_with(|| b.clone());
            }
            Some((
                day,
                Day {
                    session: !all.is_empty(),
                    rows,
                },
            ))
        })
        .collect()
}

/// The nearest session before `day`, within the scout's own look-back; `None`
/// when a day on the way was never read.
fn session_before(days: &BTreeMap<NaiveDate, Day>, day: NaiveDate) -> Option<(NaiveDate, &Day)> {
    for back in 1..=PREV_SESSION_LOOKBACK_DAYS {
        let d = day - Duration::days(back);
        if !is_weekday(d) {
            continue;
        }
        match days.get(&d) {
            Some(found) if found.session => return Some((d, found)),
            Some(_) => {}
            None => return None,
        }
    }
    None
}

/// Decision 14: `symbol`'s grouped close on `session` and the session
/// before, and its high, low and close on up to [`FORWARD_SESSIONS`]
/// sessions after, as fetched. The window ends early at a weekday the run
/// never read (past yesterday, or a failed read); a session where the
/// symbol has no row is one bar short, so the line is not complete.
fn forward_line(
    days: &BTreeMap<NaiveDate, Day>,
    session: NaiveDate,
    symbol: &str,
) -> Option<ForwardLine> {
    let close = days.get(&session)?.rows.get(symbol)?.close;
    let prev_close = session_before(days, session)
        .and_then(|(_, d)| d.rows.get(symbol))
        .map(|b| b.close);
    let mut bars = Vec::new();
    let mut found = 0;
    let mut day = session;
    while found < FORWARD_SESSIONS {
        day = next_weekday(day);
        let Some(d) = days.get(&day) else { break };
        if !d.session {
            continue;
        }
        found += 1;
        if let Some(b) = d.rows.get(symbol) {
            bars.push(ForwardBar {
                date: day,
                high: b.high,
                low: b.low,
                close: b.close,
            });
        }
    }
    Some(ForwardLine {
        session,
        symbol: symbol.to_string(),
        close,
        prev_close,
        complete: bars.len() == FORWARD_SESSIONS,
        bars,
    })
}

/// The vendor's basis across one split: the symbol's close on the ex-date
/// session and on the session before, as fetched. `None` unless both days
/// were read and both have a row for it.
fn split_check(days: &BTreeMap<NaiveDate, Day>, split: &Split) -> Option<SplitCheckLine> {
    let on = days.get(&split.ex_date).filter(|d| d.session)?;
    let (before_date, before) = session_before(days, split.ex_date)?;
    Some(SplitCheckLine {
        symbol: split.symbol.clone(),
        ex_date: split.ex_date,
        old_rate: split.old_rate,
        new_rate: split.new_rate,
        close_before: before.rows.get(&split.symbol)?.close,
        close_on: on.rows.get(&split.symbol)?.close,
        before_date,
    })
}

// ---------- the run line ----------

/// The process's peak resident set (`VmHWM`), in kB; `None` where
/// `/proc/self/status` does not say.
pub fn peak_rss_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))?
        .trim()
        .strip_suffix("kB")?
        .trim()
        .parse()
        .ok()
}

/// Every scan and swing knob the run used, by its variable's name: numbers
/// as numbers, decimals, times and lists as strings. `REDIS_URL` is left
/// out: it is an address, and can carry a password.
fn config_knobs(cfg: &ScanConfig, movers_walk_top_n: usize) -> BTreeMap<String, Value> {
    // Destructured in full, so a knob added to either struct does not
    // compile here until the run line carries it.
    let ScanConfig {
        run_at_et,
        top_n,
        movers_top,
        shortlist,
        bars_lookback,
        min_price,
        min_avg_volume_20d,
        max_spread_bps,
        earnings_blackout_days,
        earnings_lookahead_days,
        news_days_back,
        news_min_articles,
        mover_bonus,
        funnel,
        swing,
    } = cfg;
    let SwingConfig {
        min_price: swing_min_price,
        max_abs_change_pct,
        min_dollar_volume,
        excluded_cap_tiers,
        asset_classes,
        exclude_sic,
        shortlist: swing_shortlist,
        benchmark,
        min_avg_volume_20d: swing_min_avg_volume_20d,
        max_atr_pct,
        max_move_atr,
        max_run_20d_pct,
        max_volume_ratio_20,
        pin_gap_pct,
        pin_min_sessions,
        pin_range_pct,
        ca_lookback_days,
        ca_lookahead_days,
        level_max_dist_pct,
        min_geometry_rr,
        min_stop_atr,
        setups,
        max_per_setup,
        hint,
        redis_url: _,
    } = swing;
    let d = |v: &Decimal| json!(v.to_string());
    let list = |v: &[String]| json!(v.join(","));
    let knobs = [
        (
            "IDEA_SCAN_AT_ET",
            json!(run_at_et.format("%H:%M").to_string()),
        ),
        ("IDEA_SCAN_TOP_N", json!(top_n)),
        ("IDEA_SCAN_MOVERS_TOP", json!(movers_top)),
        ("IDEA_SCAN_SHORTLIST", json!(shortlist)),
        ("IDEA_BARS_LOOKBACK", json!(bars_lookback)),
        ("IDEA_MIN_PRICE", d(min_price)),
        ("IDEA_MIN_AVG_VOLUME_20D", d(min_avg_volume_20d)),
        ("IDEA_MAX_SPREAD_BPS", d(max_spread_bps)),
        ("IDEA_EARNINGS_BLACKOUT_DAYS", json!(earnings_blackout_days)),
        (
            "IDEA_EARNINGS_LOOKAHEAD_DAYS",
            json!(earnings_lookahead_days),
        ),
        ("IDEA_NEWS_DAYS_BACK", json!(news_days_back)),
        ("IDEA_NEWS_MIN_ARTICLES", json!(news_min_articles)),
        ("IDEA_MOVER_BONUS", d(mover_bonus)),
        (
            "IDEA_SCAN_FUNNEL",
            json!(match funnel {
                Funnel::Movers => "movers",
                Funnel::Swing => "swing",
            }),
        ),
        ("IDEA_SWING_MIN_PRICE", d(swing_min_price)),
        ("IDEA_SWING_MAX_ABS_CHANGE_PCT", d(max_abs_change_pct)),
        ("IDEA_SWING_MIN_DOLLAR_VOLUME", d(min_dollar_volume)),
        ("IDEA_SWING_EXCLUDED_CAP_TIERS", list(excluded_cap_tiers)),
        ("IDEA_SWING_ASSET_CLASSES", list(asset_classes)),
        ("IDEA_SWING_EXCLUDE_SIC", list(exclude_sic)),
        ("IDEA_SWING_SHORTLIST", json!(swing_shortlist)),
        ("IDEA_SWING_BENCHMARK", json!(benchmark)),
        ("IDEA_SWING_MIN_AVG_VOLUME_20D", d(swing_min_avg_volume_20d)),
        ("IDEA_SWING_MAX_ATR_PCT", d(max_atr_pct)),
        ("IDEA_SWING_MAX_MOVE_ATR", d(max_move_atr)),
        ("IDEA_SWING_MAX_RUN_20D_PCT", d(max_run_20d_pct)),
        ("IDEA_SWING_MAX_VOLUME_RATIO_20", d(max_volume_ratio_20)),
        ("IDEA_SWING_PIN_GAP_PCT", d(pin_gap_pct)),
        ("IDEA_SWING_PIN_MIN_SESSIONS", json!(pin_min_sessions)),
        ("IDEA_SWING_PIN_RANGE_PCT", d(pin_range_pct)),
        ("IDEA_SWING_CA_LOOKBACK_DAYS", json!(ca_lookback_days)),
        ("IDEA_SWING_CA_LOOKAHEAD_DAYS", json!(ca_lookahead_days)),
        ("IDEA_SWING_LEVEL_MAX_DIST_PCT", d(level_max_dist_pct)),
        ("IDEA_SWING_MIN_GEOMETRY_RR", d(min_geometry_rr)),
        ("IDEA_SWING_MIN_STOP_ATR", d(min_stop_atr)),
        (
            "IDEA_SWING_SETUPS",
            json!(setups
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(",")),
        ),
        ("IDEA_SWING_MAX_PER_SETUP", json!(max_per_setup)),
        (
            "IDEA_SWING_HINT",
            json!(match hint {
                SwingHint::Setup => "setup",
                SwingHint::Structural => "structural",
                SwingHint::Off => "off",
            }),
        ),
        // Not a variable: the dry run's own (decision 9).
        ("dry_run.movers_walk_top_n", json!(movers_walk_top_n)),
    ];
    knobs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

// ---------- the run ----------

/// `f` until it answers, up to [`ATTEMPTS`] tries `delay` apart.
async fn retrying<T, Fut>(
    delay: StdDuration,
    what: &str,
    mut f: impl FnMut() -> Fut,
) -> SourceResult<T>
where
    Fut: Future<Output = SourceResult<T>>,
{
    let mut attempt = 1;
    loop {
        match f().await {
            Err(e) if attempt < ATTEMPTS => {
                tracing::warn!(attempt, error = %e, "dry run: {what} failed; trying again");
                attempt += 1;
                tokio::time::sleep(delay).await;
            }
            done => return done,
        }
    }
}

/// The symbols `--explain` asks about on `session`, each once.
fn explain_symbols(pairs: &[ExplainPair], session: NaiveDate) -> BTreeSet<String> {
    pairs
        .iter()
        .filter(|p| p.session.is_none_or(|s| s == session))
        .map(|p| p.symbol.clone())
        .collect()
}

/// The dry run: every weekday from `args.from` to `args.to` that has grouped
/// bars, and is before the run's own New York day, is a session, scanned
/// by the movers funnel (walked
/// [`MOVERS_WALK_FACTOR`] times `top_n` deep) and then the swing funnel,
/// each through a [`View`] of the session; with `args.twice`, each scan
/// runs again from what it saw right after. Then the forward bars of every
/// session's candidates and explained symbols, the split checks, and the
/// run line, which is also returned. Every line goes to `out` as it is
/// made: a session's lines as its scans finish.
///
/// A funnel that fails is retried ([`ATTEMPTS`]) and then printed with its
/// error; the run goes on. The run itself fails only when its corporate
/// actions cannot be read: the as-known filter and the split undo both
/// stand on them.
pub async fn run<V: Vendors>(
    vendors: &V,
    cfg: &ScanConfig,
    args: &RunArgs,
    clock: &Clock,
    out: &mut dyn FnMut(Line),
) -> anyhow::Result<RunLine> {
    anyhow::ensure!(
        args.from <= args.to,
        "--from {} is after --to {}",
        args.from,
        args.to
    );
    let started = Instant::now();
    let memo = Memo::new(vendors, clock.today);

    // Decision 8: one query whose processing-date window holds every
    // session's.
    let (union_from, _) = ca_query_window(args.from, &cfg.swing);
    let (_, union_to) = ca_query_window(args.to, &cfg.swing);
    retrying(clock.retry_delay, "the run's corporate actions", || {
        memo.load_union(union_from, union_to)
    })
    .await
    .context("the run's corporate actions (the as-known filter and the split undo need them)")?;

    let movers_cfg = ScanConfig {
        top_n: cfg.top_n.saturating_mul(MOVERS_WALK_FACTOR),
        ..cfg.clone()
    };
    let mut twice = Twice {
        checked: args.twice,
        identical: args.twice,
        differing: Vec::new(),
        pass2_vendor_calls: 0,
    };
    let mut sessions = 0;
    let mut forward: Vec<(NaiveDate, Vec<String>)> = Vec::new();

    for session in weekdays(args.from, args.to) {
        // Only completed sessions: the run's own New York day, or a later
        // one, has no final bars to replay (and its grouped answer may be
        // a partial day's).
        if session >= clock.today {
            tracing::warn!(%session, today = %clock.today, "dry run: not a completed session; stopping there");
            break;
        }
        // Decision 5: a weekday with no grouped bars is no session. A read
        // that failed decides nothing: the scans read it again, retrying,
        // and say why if it fails for them too.
        if matches!(memo.grouped(session).await, Ok(rows) if rows.is_empty()) {
            continue;
        }
        let at = scan_time(session, cfg, clock.started)?;
        let explain = explain_symbols(&args.explain, session);
        let mut wanted: Vec<String> = Vec::new();
        let mut printed = false;
        for (which, which_cfg) in [(Which::Movers, &movers_cfg), (Which::Swing, cfg)] {
            let first = first_pass(&memo, which, at, which_cfg, clock.retry_delay).await;
            let grouped = memo.cached_grouped(session);
            let Some(line) = session_line(
                which,
                &at,
                cfg.top_n,
                which_cfg.top_n,
                &first,
                grouped.as_deref().map(Vec::as_slice),
                &explain,
                &cfg.swing,
            )?
            else {
                continue;
            };
            out(Line::Session(line));
            printed = true;
            if let Ok((req, _)) = &first.result {
                // The movers set is the walk's first `top_n` (decision 9).
                let take = match which {
                    Which::Movers => cfg.top_n,
                    Which::Swing => req.candidates.len(),
                };
                wanted.extend(req.candidates.iter().take(take).map(|c| c.symbol.clone()));
            }
            if args.twice {
                let view = View::replay(&memo, &first.seen.transcript, at);
                let again = scan_with(which, &view, &at, which_cfg).await;
                // Reads pass 1 did not make: no vendor is asked them.
                twice.pass2_vendor_calls += view.misses();
                if !same(&first.result, &again) {
                    twice.identical = false;
                    twice.differing.push((session, which.version().to_string()));
                }
            }
        }
        if printed {
            sessions += 1;
            wanted.extend(explain);
            let mut once = HashSet::new();
            wanted.retain(|s| once.insert(s.clone()));
            forward.push((session, wanted));
        }
        // Each answer kept for this session's scans is keyed by it.
        memo.forget_session();
    }

    // Decision 14: the weekdays after `--to`, up to yesterday (today's bars
    // are not final) and at most ten days on, for the forward bars.
    let last =
        (clock.today - Duration::days(1)).min(args.to + Duration::days(FORWARD_DAYS_PAST_TO));
    for day in weekdays(args.to + Duration::days(1), last) {
        if let Err(e) = memo.grouped(day).await {
            tracing::warn!(%day, error = %e, "dry run: grouped bars for the forward window unavailable");
        }
    }
    let symbols: BTreeSet<String> = forward
        .iter()
        .flat_map(|(_, s)| s.iter().cloned())
        .chain(memo.splits().iter().map(|s| s.symbol.clone()))
        .collect();
    let days = days(&memo, &symbols);
    for (session, wanted) in &forward {
        for symbol in wanted {
            if let Some(line) = forward_line(&days, *session, symbol) {
                out(Line::Forward(line));
            }
        }
    }
    for split in memo.splits() {
        if let Some(line) = split_check(&days, split) {
            out(Line::SplitCheck(line));
        }
    }

    let run = RunLine {
        from: args.from,
        to: args.to,
        sessions,
        secs_total: started.elapsed().as_secs_f64(),
        peak_rss_kb: peak_rss_kb(),
        calls_total: memo.calls(),
        twice,
        config: config_knobs(cfg, movers_cfg.top_n),
        today_inputs: TodayInputs {
            asset_list: "today".into(),
            universe_facts: "today".into(),
            earnings_calendar: Some("today".into()),
            asset_count: memo.asset_count(),
        },
    };
    out(Line::Run(run.clone()));
    Ok(run)
}

#[cfg(test)]
mod tests {
    use rust_decimal_macros::dec;

    use super::*;
    use crate::dryrun::fakes::{self, d, market, s1, s2, s3, scan_cfg, started, today};
    use crate::dryrun::lines::{parse_log, ListedAhead};

    fn clock() -> Clock {
        Clock {
            started: started(),
            today: today(),
            retry_delay: StdDuration::ZERO,
        }
    }

    fn pairs(raw: &[&str]) -> Vec<ExplainPair> {
        raw.iter().map(|p| p.parse().unwrap()).collect()
    }

    /// The three sessions, both passes, every line kept.
    async fn run_on(m: &fakes::Market, twice: bool, explain: &[&str]) -> (RunLine, Vec<Line>) {
        run_with(m, &scan_cfg(), twice, explain).await
    }

    async fn run_with(
        m: &fakes::Market,
        cfg: &ScanConfig,
        twice: bool,
        explain: &[&str],
    ) -> (RunLine, Vec<Line>) {
        let args = RunArgs {
            from: s1(),
            to: s3(),
            twice,
            explain: pairs(explain),
        };
        let mut lines = Vec::new();
        let run = run(m, cfg, &args, &clock(), &mut |l| lines.push(l))
            .await
            .unwrap();
        (run, lines)
    }

    fn sessions(lines: &[Line]) -> Vec<&SessionLine> {
        lines
            .iter()
            .filter_map(|l| match l {
                Line::Session(s) => Some(s),
                _ => None,
            })
            .collect()
    }

    fn line<'l>(lines: &'l [Line], session: NaiveDate, funnel: &str) -> &'l SessionLine {
        sessions(lines)
            .into_iter()
            .find(|s| s.session == session && s.funnel == funnel)
            .unwrap_or_else(|| panic!("no {funnel} line for {session}"))
    }

    fn candidates(line: &SessionLine) -> Vec<String> {
        line.req.as_ref().unwrap()["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["symbol"].as_str().unwrap().to_string())
            .collect()
    }

    /// Each candidate and its `is_top_mover`, in the request's order.
    fn top_movers(line: &SessionLine) -> Vec<(String, bool)> {
        line.req.as_ref().unwrap()["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["symbol"].as_str().unwrap().to_string(),
                    c["rank_facts"]["is_top_mover"].as_bool().unwrap(),
                )
            })
            .collect()
    }

    fn fate(line: &SessionLine, symbol: &str) -> (Fate, Vec<String>, Option<usize>) {
        let e = &line.explain[symbol];
        (e.fate, e.reasons.clone(), e.rank)
    }

    fn dropped(reason: &str) -> (Fate, Vec<String>, Option<usize>) {
        (Fate::Dropped, vec![reason.to_string()], None)
    }

    const NOT_REACHED: (Fate, Vec<String>, Option<usize>) = (Fate::NotReached, Vec::new(), None);
    const NOT_IN_SESSION: (Fate, Vec<String>, Option<usize>) =
        (Fate::NotInSession, Vec::new(), None);

    fn forwards(lines: &[Line]) -> Vec<&ForwardLine> {
        lines
            .iter()
            .filter_map(|l| match l {
                Line::Forward(f) => Some(f),
                _ => None,
            })
            .collect()
    }

    const EXPLAIN: [&str; 8] = [
        "*:PULL",
        "*:QUIET",
        "*:LATE",
        "*:NEWCO",
        "*:AMTD",
        "*:MOVR",
        "2026-10-15:BASE",
        "2026-10-19:WARNr",
    ];

    /// The built market's three sessions, both funnels (the market's
    /// symbols say what each should come to). Every line printed parses back
    /// as the line it was; the order is the sessions' lines as they
    /// finished, then the forward lines, the split checks and the run line.
    #[tokio::test]
    async fn the_run_on_the_built_market() {
        let m = market();
        let (run, lines) = run_on(&m, true, &EXPLAIN).await;
        let log: String = lines
            .iter()
            .map(|l| format!("{}\n", l.to_log_line().unwrap()))
            .collect();
        assert_eq!(parse_log(&log).unwrap(), lines);
        // `DRYRUN_LOG=<file>` keeps the log, to try `idea_scan_dryrun
        // compare` on by hand.
        if let Ok(path) = std::env::var("DRYRUN_LOG") {
            std::fs::write(path, &log).unwrap();
        }
        let kinds: Vec<&str> = lines
            .iter()
            .map(|l| match l {
                Line::Session(_) => "session",
                Line::Forward(_) => "forward",
                Line::SplitCheck(_) => "split_check",
                Line::Run(_) => "run",
            })
            .collect();
        let mut order = kinds.clone();
        order.dedup();
        assert_eq!(order, ["session", "forward", "split_check", "run"]);
        assert_eq!(
            sessions(&lines)
                .iter()
                .map(|s| (s.session, s.funnel.as_str(), s.walk_top_n, s.top_n))
                .collect::<Vec<_>>(),
            [
                (s1(), funnel::MOVERS_V1, 6, 2),
                (s1(), funnel::SWING_V1, 2, 2),
                (s2(), funnel::MOVERS_V1, 6, 2),
                (s2(), funnel::SWING_V1, 2, 2),
                (s3(), funnel::MOVERS_V1, 6, 2),
                (s3(), funnel::SWING_V1, 2, 2),
            ]
        );
        assert_eq!(run.sessions, 3);

        // S1, scanned Friday 10-16 at 08:30 New York.
        let movers = line(&lines, s1(), funnel::MOVERS_V1);
        assert_eq!((movers.scan_day, movers.now), (s2(), fakes::scan_now(s2())));
        assert!(movers.error.is_none());
        // Rebuilt by hand: WARNr +100% and MOVR +30% gain; every other
        // symbol moved +1%, so the two "losers" are the first two by name.
        let cut = movers.movers.as_ref().unwrap();
        assert_eq!(cut.symbols, ["WARNr", "MOVR", "AMTD", "BASE"]);
        assert_eq!(
            (cut.gainer_cut_pct, cut.loser_cut_pct),
            (Some(dec!(30)), Some(dec!(1)))
        );
        assert_eq!(candidates(movers), ["MOVR", "BASE", "RALLY", "PULL"]);
        assert_eq!(
            fate(movers, fakes::PULL),
            (Fate::Candidate, vec![], Some(4))
        );
        assert_eq!(
            fate(movers, fakes::BASE),
            (Fate::Candidate, vec![], Some(2))
        );
        // AMTD is read back before its 60-to-1 split: 0.505, under $1.
        assert_eq!(fate(movers, fakes::AMTD), dropped(dr::PRICE_BELOW_FLOOR));
        assert_eq!(movers.splits_undone.len(), 1);
        assert_eq!(movers.splits_undone[0].symbol, fakes::AMTD);
        // No news by the scan for QUIET, nor for LATE (its article came an
        // hour later).
        assert_eq!(fate(movers, fakes::QUIET), dropped(dr::NO_RECENT_NEWS));
        assert_eq!(fate(movers, fakes::LATE), dropped(dr::NO_RECENT_NEWS));
        assert_eq!(fate(movers, fakes::NEWCO), NOT_IN_SESSION);
        assert_eq!(
            movers.post_shortlist_drops,
            [
                (fakes::LATE.to_string(), dr::NO_RECENT_NEWS.to_string()),
                (fakes::QUIET.to_string(), dr::NO_RECENT_NEWS.to_string())
            ]
        );
        assert_eq!(movers.ca_hindsight_excluded, None);
        // Grouped twice, the screener, six bars, one quote call, six news
        // reads, one calendar: what the scan costs live.
        assert_eq!(
            movers.calls,
            Calls {
                massive: 2,
                alpaca: 14,
                finnhub: 1,
                redis: 0
            }
        );

        let swing = line(&lines, s1(), funnel::SWING_V1);
        assert_eq!(candidates(swing), ["BASE", "RALLY"]);
        assert_eq!(fate(swing, fakes::PULL), NOT_REACHED);
        assert_eq!(fate(swing, fakes::QUIET), NOT_REACHED);
        assert_eq!(fate(swing, fakes::MOVR), dropped(dr::MOVE_TOO_EXTENDED));
        assert_eq!(fate(swing, fakes::AMTD), dropped(dr::PRICE_BELOW_FLOOR));
        assert!(swing.movers.is_none());
        // The six 10-19 reverse splits and FUTR's, all processed after
        // 10-16, are out of S1's answer.
        assert_eq!(swing.ca_hindsight_excluded, Some(7));
        assert!(!swing.explain.contains_key(fakes::WARNR));
        assert!(!line(&lines, s2(), funnel::SWING_V1)
            .explain
            .contains_key(fakes::BASE));

        // S2, scanned Monday 10-19, AMTD's ex-date: nothing undone, AMTD
        // at 30, and the split known and ahead of the session.
        let movers = line(&lines, s2(), funnel::MOVERS_V1);
        // Friday against Thursday: every symbol -0.99%, MOVR -23% and
        // WARNr -50%, so the gainers are the first two by name.
        let cut = movers.movers.as_ref().unwrap();
        assert_eq!(cut.symbols, ["AMTD", "BASE", "WARNr", "MOVR"]);
        assert_eq!(
            (cut.gainer_cut_pct, cut.loser_cut_pct),
            (Some(dec!(-0.990099)), Some(dec!(-23.076923)))
        );
        assert!(movers.splits_undone.is_empty());
        assert_eq!(
            fate(movers, fakes::AMTD),
            (Fate::Candidate, vec![], Some(3))
        );
        assert_eq!(
            fate(movers, fakes::LATE),
            (Fate::Candidate, vec![], Some(5))
        );
        assert_eq!(fate(movers, fakes::QUIET), NOT_REACHED);
        let swing = line(&lines, s2(), funnel::SWING_V1);
        assert_eq!(
            fate(swing, fakes::AMTD),
            dropped(dr::PENDING_CORPORATE_ACTION)
        );
        assert_eq!(swing.ca_hindsight_excluded, Some(1));

        // S3: NEWCO lists with no close before; AMTD's split is behind it.
        let movers = line(&lines, s3(), funnel::MOVERS_V1);
        // A Monday: the movers list is rebuilt against Friday 10-16, past
        // the weekend's empty grouped reads. WARNr +100% and MOVR +30%
        // gain; every other symbol +2%, so the two "losers" are the first
        // two by name, and the candidates among them are top movers.
        let cut = movers.movers.as_ref().unwrap();
        assert_eq!(cut.symbols, ["WARNr", "MOVR", "AMTD", "BASE"]);
        assert_eq!(
            (cut.gainer_cut_pct, cut.loser_cut_pct),
            (Some(dec!(30)), Some(dec!(2)))
        );
        assert_eq!(
            top_movers(movers),
            [
                ("MOVR", true),
                ("BASE", true),
                ("AMTD", true),
                ("RALLY", false),
                ("LATE", false),
                ("PULL", false)
            ]
            .map(|(s, m)| (s.to_string(), m))
        );
        assert_eq!(fate(movers, fakes::NEWCO), dropped(dr::NO_PREVIOUS_CLOSE));
        assert_eq!(fate(movers, fakes::WARNR), dropped(dr::NOT_EQUITY_SYMBOL));
        // A Monday: grouped for Monday, then Sunday, Saturday and Friday.
        assert_eq!(movers.calls.massive, 4);
        let swing = line(&lines, s3(), funnel::SWING_V1);
        assert_eq!(fate(swing, fakes::AMTD), dropped(dr::CORPORATE_ACTION));
        assert_eq!(swing.ca_hindsight_excluded, Some(0));

        // Bars read to each session and news to each scan's now, never to
        // the real now.
        let asked = m.asked();
        assert_eq!((asked.unbounded_bars, asked.unbounded_news), (0, 0));
        assert!(asked
            .bars
            .iter()
            .all(|(_, until)| [s1(), s2(), s3()].contains(until)));
        assert!(asked
            .news
            .iter()
            .all(|(_, until)| [s2(), s3(), d(2026, 10, 20)]
                .map(fakes::scan_now)
                .contains(until)));

        // The forward bars: each session's candidates (movers' first two)
        // and its explained symbols with a row, as fetched (AMTD at 30.30,
        // not 0.505), five sessions on but for S3's, read on 10-24.
        let fwd = forwards(&lines);
        let of = |session: NaiveDate| {
            fwd.iter()
                .filter(|f| f.session == session)
                .map(|f| f.symbol.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            of(s1()),
            ["MOVR", "BASE", "RALLY", "AMTD", "LATE", "PULL", "QUIET"]
        );
        let amtd = fwd
            .iter()
            .find(|f| f.session == s1() && f.symbol == fakes::AMTD)
            .unwrap();
        assert_eq!(
            (amtd.close, amtd.prev_close),
            (dec!(30.30), Some(dec!(30.00)))
        );
        assert_eq!(
            amtd.bars.iter().map(|b| b.date).collect::<Vec<_>>(),
            [
                s2(),
                s3(),
                d(2026, 10, 20),
                d(2026, 10, 21),
                d(2026, 10, 22)
            ]
        );
        assert_eq!(amtd.bars[1].high, dec!(30.6) * dec!(1.01));
        assert!(fwd.iter().filter(|f| f.session != s3()).all(|f| f.complete));
        let late = fwd.iter().filter(|f| f.session == s3());
        assert!(late.clone().all(|f| !f.complete && f.bars.len() == 4));
        let newco = fwd.iter().find(|f| f.symbol == fakes::NEWCO).unwrap();
        assert_eq!((newco.session, newco.prev_close), (s3(), None));

        // The vendor's basis across AMTD's split: one basis (as fetched).
        let checks: Vec<&SplitCheckLine> = lines
            .iter()
            .filter_map(|l| match l {
                Line::SplitCheck(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(
            checks,
            [&SplitCheckLine {
                symbol: fakes::AMTD.into(),
                ex_date: s3(),
                old_rate: dec!(60),
                new_rate: dec!(1),
                close_before: dec!(30.00),
                close_on: dec!(30.60),
                before_date: s2(),
            }]
        );

        // The run line: every call the vendors were asked, the knobs, the
        // today's inputs.
        assert_eq!(run.calls_total.total(), asked.total() as u64);
        assert_eq!(run.config["IDEA_SCAN_TOP_N"], json!(2));
        assert_eq!(run.config["IDEA_SWING_MIN_PRICE"], json!("5"));
        assert_eq!(run.config["IDEA_SCAN_AT_ET"], json!("08:30"));
        assert_eq!(run.config["dry_run.movers_walk_top_n"], json!(6));
        assert!(!run.config.contains_key("REDIS_URL"));
        assert_eq!(run.today_inputs.asset_count, Some(9));
        assert_eq!(run.today_inputs.earnings_calendar.as_deref(), Some("today"));
        assert_eq!(&lines[lines.len() - 1], &Line::Run(run));
    }

    /// A swing candidate named by a corporate action processed after the
    /// scan day is recorded beside the line: BASE's spin-off (ex 10-21) is
    /// processed 10-20, after S1's and S2's scan mornings, so the replay
    /// posts BASE there while Alpaca may already have listed the action. On
    /// S3's (10-20) it is known, and the funnel drops BASE for it. compare
    /// removes the named candidates in its sensitivity.
    #[tokio::test]
    async fn a_candidate_named_by_an_action_processed_later_is_listed_ahead() {
        let mut m = market();
        m.actions.push(fakes::split(
            fakes::BASE,
            context_sources::CorporateActionKind::SpinOff,
            d(2026, 10, 21),
            d(2026, 10, 20),
            dec!(1),
            dec!(1),
        ));
        let (_, lines) = run_on(&m, false, &["*:BASE"]).await;
        let spin = ListedAhead {
            symbol: fakes::BASE.into(),
            kind: "spin_off".into(),
            date: d(2026, 10, 21),
            process_date: d(2026, 10, 20),
        };
        let swing = line(&lines, s1(), funnel::SWING_V1);
        assert_eq!(candidates(swing), ["BASE", "RALLY"]);
        assert_eq!(swing.ca_listed_ahead, Some(vec![spin.clone()]));
        // The other actions processed later name no candidate.
        assert_eq!(swing.ca_hindsight_excluded, Some(8));
        assert_eq!(line(&lines, s1(), funnel::MOVERS_V1).ca_listed_ahead, None);
        let swing = line(&lines, s3(), funnel::SWING_V1);
        assert_eq!(
            fate(swing, fakes::BASE),
            dropped(dr::PENDING_CORPORATE_ACTION)
        );
        assert_eq!(swing.ca_listed_ahead, Some(Vec::new()));

        let log: String = lines
            .iter()
            .map(|l| format!("{}\n", l.to_log_line().unwrap()))
            .collect();
        let report =
            crate::dryrun::compare::run_compare(&log, &json!({"ideas": []}).to_string()).unwrap();
        assert!(report
            .listed_ahead
            .candidates
            .contains(&(s1(), fakes::BASE.to_string())));
        let s1_kept = |g: &crate::dryrun::compare::G3| {
            g.per_session
                .iter()
                .find(|r| r.session == s1())
                .unwrap()
                .candidates
        };
        assert_eq!(s1_kept(&report.g3), 2);
        assert_eq!(s1_kept(&report.listed_ahead.g3_removed), 1);
    }

    /// Decision 10: the second pass came out the same with every list
    /// reversed, and asked no vendor anything: the run made exactly the
    /// calls a run without `--twice` makes.
    #[tokio::test]
    async fn twice_comes_out_the_same_and_calls_no_vendor() {
        let m = market();
        let (run, _) = run_on(&m, true, &EXPLAIN).await;
        assert_eq!(
            run.twice,
            Twice {
                checked: true,
                identical: true,
                differing: Vec::new(),
                pass2_vendor_calls: 0,
            }
        );
        let once = market();
        let (single, _) = run_on(&once, false, &EXPLAIN).await;
        assert_eq!(once.asked(), m.asked());
        assert_eq!(single.calls_total, run.calls_total);
        assert!(!single.twice.checked && !single.twice.identical);
    }

    /// A vendor that repeats a symbol's row the session before, with
    /// another close: the movers funnel reads whichever came last
    /// (`universe::shortlist` collects a map), so reversed, PULL moves
    /// differently and `--twice` says so for S1's movers scan. The swing
    /// funnel keeps the row with the most volume either way, as does the
    /// rebuilt movers list.
    #[tokio::test]
    async fn twice_catches_a_funnel_that_reads_the_vendors_order() {
        let mut m = market();
        let before = d(2026, 10, 14);
        m.grouped.get_mut(&before).unwrap().push(fakes::row(
            fakes::PULL,
            before,
            dec!(50),
            dec!(10),
        ));
        let (run, lines) = run_on(&m, true, &[]).await;
        assert_eq!(run.twice.differing, [(s1(), funnel::MOVERS_V1.to_string())]);
        assert!(!run.twice.identical);
        assert_eq!(run.twice.pass2_vendor_calls, 0);
        // Pass 1 read the last copy: +94.7%, a "mover" from 50.
        let pull = line(&lines, s1(), funnel::MOVERS_V1).req.as_ref().unwrap()["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["symbol"] == fakes::PULL)
            .unwrap()["rank_facts"]["change_pct"]
            .clone();
        assert_eq!(pull, json!("94.728"));
    }

    /// `--twice` compares each symbol's drop reasons, not only the counts:
    /// two ledgers that drop the same number for each reason, but swap which
    /// symbol each was for, differ. The order across symbols is not
    /// compared (pass 2 reverses the rows on purpose).
    #[test]
    fn twice_compares_which_symbol_each_drop_was_for() {
        let req = || CandidatesReq {
            scan_date: s1(),
            universe: 3,
            ranked: 1,
            candidates: Vec::new(),
            dropped: BTreeMap::from([
                (dr::HELD.to_string(), 1),
                (dr::PRICE_BELOW_FLOOR.to_string(), 1),
            ]),
        };
        let drops = |order: &[(&str, &'static str)]| {
            let mut d = Drops::new();
            for (symbol, reason) in order {
                d.record_drop(symbol, reason);
            }
            d
        };
        let x_held = [("X", dr::HELD), ("Y", dr::PRICE_BELOW_FLOOR)];
        let y_held = [("Y", dr::HELD), ("X", dr::PRICE_BELOW_FLOOR)];
        let a: Scanned = Ok((req(), drops(&x_held)));
        assert!(!same(&a, &Ok((req(), drops(&y_held)))));
        assert!(same(&a, &Ok((req(), drops(&x_held)))));
        // The same drops, recorded in the other order across symbols.
        let reversed = [("Y", dr::PRICE_BELOW_FLOOR), ("X", dr::HELD)];
        assert!(same(&a, &Ok((req(), drops(&reversed)))));
    }

    /// A read pass 2 asks that pass 1 did not make is counted on the run
    /// line, and no vendor is asked it. PULL's repeated row the session
    /// before S1 (as in the test above) moves it +94.7% in pass 1 and +1%
    /// in pass 2; with a three-symbol shortlist (two movers and the
    /// largest other move), pass 1 shortlists PULL and pass 2 LATE (first
    /// by name of the +1% ties), whose bars and news pass 1 never read.
    #[tokio::test]
    async fn twice_counts_the_reads_pass_two_asks_that_pass_one_did_not() {
        let mut m = market();
        let before = d(2026, 10, 14);
        m.grouped.get_mut(&before).unwrap().push(fakes::row(
            fakes::PULL,
            before,
            dec!(50),
            dec!(10),
        ));
        let cfg = ScanConfig {
            shortlist: 3,
            ..scan_cfg()
        };
        let (run, _) = run_with(&m, &cfg, true, &[]).await;
        assert!(run.twice.pass2_vendor_calls > 0, "{:?}", run.twice);
        assert!(!run.twice.identical);
        assert_eq!(run.twice.differing, [(s1(), funnel::MOVERS_V1.to_string())]);
        // Pass 2 asked no vendor anything: the run made a single run's calls.
        let once = {
            let mut o = market();
            o.grouped = m.grouped.clone();
            o
        };
        let (single, _) = run_with(&once, &cfg, false, &[]).await;
        assert_eq!(single.calls_total, run.calls_total);
    }

    /// A forward window where the symbol has no row on one session (halted,
    /// or delisted) is one bar short, so not complete, though five sessions
    /// were read: BASE has no 10-20 row.
    #[tokio::test]
    async fn a_forward_window_missing_a_row_is_not_complete() {
        let mut m = market();
        m.grouped
            .get_mut(&d(2026, 10, 20))
            .unwrap()
            .retain(|b| b.symbol != fakes::BASE);
        let (_, lines) = run_on(&m, false, &[]).await;
        let fwd = forwards(&lines);
        let of = |symbol: &str| {
            *fwd.iter()
                .find(|f| f.session == s1() && f.symbol == symbol)
                .unwrap()
        };
        let base = of(fakes::BASE);
        assert_eq!(
            base.bars.iter().map(|b| b.date).collect::<Vec<_>>(),
            [s2(), s3(), d(2026, 10, 21), d(2026, 10, 22)]
        );
        assert!(!base.complete);
        let movr = of(fakes::MOVR);
        assert!(movr.complete && movr.bars.len() == FORWARD_SESSIONS);
    }

    /// A funnel whose vendor keeps failing is tried three times, then
    /// printed with its error and no request; the run goes on to the next
    /// funnel and session. Its second pass fails the same way, from what
    /// the first saw.
    #[tokio::test]
    async fn a_failing_funnel_is_retried_then_printed_with_its_error() {
        let mut m = market();
        m.many_down_on = Some(s2());
        let (run, lines) = run_on(&m, true, &["*:PULL"]).await;
        let swing = line(&lines, s2(), funnel::SWING_V1);
        assert!(swing.req.is_none() && swing.explain.is_empty());
        assert_eq!(
            swing.error,
            Some(ScanFailure {
                source: scan_source::ALPACA.into(),
                kind: scan_failure::UPSTREAM.into(),
                status: Some(503),
            })
        );
        let asked = m.asked();
        assert_eq!(asked.many.iter().filter(|(_, u)| *u == s2()).count(), 3);
        // Every try's reads are counted (three multi-bar reads among them).
        assert_eq!(swing.calls.redis, 3);
        assert!(line(&lines, s3(), funnel::SWING_V1).req.is_some());
        assert_eq!(run.sessions, 3);
        assert!(run.twice.identical && run.twice.pass2_vendor_calls == 0);
    }

    /// Decision 5: a weekday with no grouped bars is no session and prints
    /// nothing; a session with no session before it in reach fails as
    /// Massive's not-found, once, without retrying.
    #[tokio::test]
    async fn only_weekdays_with_bars_are_sessions() {
        let m = market();
        let args = RunArgs {
            from: d(2026, 10, 12),
            to: d(2026, 10, 14),
            twice: false,
            explain: Vec::new(),
        };
        let mut lines = Vec::new();
        let run = run(&m, &scan_cfg(), &args, &clock(), &mut |l| lines.push(l))
            .await
            .unwrap();
        let only = sessions(&lines);
        assert_eq!(only.len(), 2);
        assert!(only.iter().all(|s| s.session == d(2026, 10, 14)
            && s.error
                == Some(ScanFailure {
                    source: scan_source::MASSIVE.into(),
                    kind: scan_failure::NOT_FOUND.into(),
                    status: None,
                })));
        assert_eq!(run.sessions, 1);
        // 10-12, 10-13 and 10-14 once each, then 10-14's look-back past
        // them to 10-09 (both funnels, one read), then the forward window.
        assert_eq!(
            m.asked().grouped,
            [12, 13, 14, 11, 10, 9, 15, 16, 19, 20, 21, 22, 23].map(|day| d(2026, 10, day))
        );
    }

    /// The run's own New York day is no completed session, even with bars:
    /// read on 10-23, the run stops at 10-22 and never reads 10-23's bars,
    /// as a session or as a forward bar (the last is yesterday's).
    #[tokio::test]
    async fn only_completed_sessions_are_scanned() {
        let m = market();
        let args = RunArgs {
            from: d(2026, 10, 22),
            to: d(2026, 10, 26),
            twice: false,
            explain: Vec::new(),
        };
        let clock = Clock {
            today: d(2026, 10, 23),
            ..clock()
        };
        let mut lines = Vec::new();
        let run = run(&m, &scan_cfg(), &args, &clock, &mut |l| lines.push(l))
            .await
            .unwrap();
        assert_eq!(run.sessions, 1);
        assert!(sessions(&lines)
            .iter()
            .all(|s| s.session == d(2026, 10, 22)));
        assert!(!m.asked().grouped.contains(&d(2026, 10, 23)));
    }

    #[test]
    fn explain_pairs_parse() {
        assert_eq!(
            "2026-10-02:CTVA".parse::<ExplainPair>().unwrap(),
            ExplainPair {
                session: Some(d(2026, 10, 2)),
                symbol: "CTVA".into()
            }
        );
        assert_eq!(
            "*:BRK.B".parse::<ExplainPair>().unwrap(),
            ExplainPair {
                session: None,
                symbol: "BRK.B".into()
            }
        );
        for bad in ["CTVA", "2026-10-02:", "*:", "10/02:CTVA", "2026-10-02:A:B"] {
            assert!(bad.parse::<ExplainPair>().is_err(), "{bad}");
        }
    }

    /// The next weekday at 08:30 New York: 12:30Z in summer time, 13:30Z
    /// after 2026-11-01; news never past the run's own start.
    #[test]
    fn a_session_is_scanned_the_next_weekday_at_the_scan_time() {
        let cfg = scan_cfg();
        let at = scan_time(d(2026, 10, 2), &cfg, started()).unwrap();
        assert_eq!(at.scan_day, d(2026, 10, 5));
        assert_eq!(at.now, fakes::scan_now(d(2026, 10, 5)));
        assert_eq!(at.news_until, at.now);
        let at = scan_time(d(2026, 11, 6), &cfg, started()).unwrap();
        assert_eq!(at.scan_day, d(2026, 11, 9));
        assert_eq!(at.now.to_rfc3339(), "2026-11-09T13:30:00+00:00");
        // Ahead of the run (10-23's scan is Monday 10-26): news to the
        // run's start.
        let at = scan_time(d(2026, 10, 23), &cfg, started()).unwrap();
        assert_eq!(at.now, fakes::scan_now(d(2026, 10, 26)));
        assert_eq!(at.news_until, started());
    }

    /// At or after the 16:00 close the scout scans that day's session
    /// (`scan_as_of`): a 17:00 schedule (the code default) replays Friday
    /// 10-16 on Friday at 17:00 New York, 21:00Z, not on Monday; 16:00 is
    /// already the close. 15:59 is the next weekday's, as 08:30 is.
    #[test]
    fn an_after_close_scan_time_scans_the_session_itself() {
        let at_et = |h: u32, m: u32| ScanConfig {
            run_at_et: NaiveTime::from_hms_opt(h, m, 0).unwrap(),
            ..scan_cfg()
        };
        let friday = d(2026, 10, 16);
        let at = scan_time(friday, &at_et(17, 0), started()).unwrap();
        assert_eq!(at.scan_day, friday);
        assert_eq!(at.now.to_rfc3339(), "2026-10-16T21:00:00+00:00");
        assert_eq!(at.news_until, at.now);
        let at = scan_time(friday, &at_et(16, 0), started()).unwrap();
        assert_eq!(at.scan_day, friday);
        let at = scan_time(friday, &at_et(15, 59), started()).unwrap();
        assert_eq!(at.scan_day, d(2026, 10, 19));
        let at = scan_time(friday, &at_et(8, 30), started()).unwrap();
        assert_eq!(
            (at.scan_day, at.now),
            (d(2026, 10, 19), fakes::scan_now(d(2026, 10, 19)))
        );
        // The default is after the close.
        let default = ScanConfig::resolve(|_| None).unwrap();
        assert_eq!(
            default.run_at_et,
            NaiveTime::from_hms_opt(17, 0, 0).unwrap()
        );
        assert_eq!(
            scan_time(friday, &default, started()).unwrap().scan_day,
            friday
        );
    }

    /// The four keys the harness gives the run and the ConfigMap's knobs
    /// are all it reads: a reader that panics on the scout's own keys
    /// (its switch, core-api's URL and token, FRED's) is never asked them.
    /// The knobs are checked as the swing funnel's even where the funnel
    /// says movers.
    #[test]
    fn the_config_is_read_only_through_the_scans_pieces() {
        let env = |extra: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                assert!(
                    !matches!(
                        key,
                        "IDEA_SCOUT_ENABLED" | "CORE_API_URL" | "BOT_SERVICE_TOKEN"
                    ) && !key.starts_with("FRED_"),
                    "the dry run read {key}"
                );
                [
                    ("MASSIVE_API_KEY", "massive-key"),
                    ("FINNHUB_API_KEY", "finnhub-key"),
                    ("IDEA_ALPACA_KEY_ID", "idea-key-id"),
                    ("IDEA_ALPACA_SECRET_KEY", "idea-secret"),
                    ("IDEA_SCAN_FUNNEL", "movers"),
                    ("IDEA_SCAN_AT_ET", "08:30"),
                ]
                .iter()
                .chain(extra)
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
            }
        };
        let cfg = load_config(env(&[])).unwrap();
        assert_eq!(cfg.alpaca.key_id, "idea-key-id");
        assert_eq!(cfg.massive.api_key, "massive-key");
        assert_eq!(cfg.finnhub.api_key, "finnhub-key");
        assert_eq!(cfg.scan.funnel, Funnel::Movers);
        assert_eq!(cfg.scan.run_at_et.to_string(), "08:30:00");
        // 60 bars would do for movers, not for swing.
        let e = load_config(env(&[("IDEA_BARS_LOOKBACK", "60")])).unwrap_err();
        assert!(format!("{e:#}").contains("swing"), "{e:#}");
        // No vendor key: a clear error, naming it.
        let none = |key: &str| {
            assert!(key != "BOT_SERVICE_TOKEN");
            None
        };
        let e = load_config(none).unwrap_err();
        assert!(format!("{e:#}").contains("ALPACA_KEY_ID not set"), "{e:#}");
    }

    /// `compare` reads the run's own output, beside stored ideas, and
    /// judges it without failing (the built market is no census, so it
    /// says the population differs).
    #[tokio::test]
    async fn compare_judges_the_runs_own_output() {
        let m = market();
        let (_, lines) = run_on(&m, true, &EXPLAIN).await;
        let log: String = lines
            .iter()
            .map(|l| {
                format!(
                    "2026-10-24T14:00:00.0000000Z {}\n",
                    l.to_log_line().unwrap()
                )
            })
            .collect();
        let idea =
            |id: &str, symbol: &str, session: &str, posted: &str, status: &str, reason: &str| {
                json!({
                    "id": id,
                    "symbol": symbol,
                    "origin": "scan",
                    "scan_date": session,
                    "direction_hint": null,
                    "rank_score": "1045",
                    "rank_facts": {"price": "13", "change_pct": "30", "volume": "1500000",
                        "composite": "45", "is_top_mover": true, "signals": {"atr_14_pct": "6"}},
                    "status": status,
                    "status_reason": reason,
                    "expires_at": "2026-10-30T00:00:00Z",
                    "created_at": posted,
                    "updated_at": posted,
                })
            };
        let body = json!({"ideas": [
            idea("1", "MOVR", "2026-10-15", "2026-10-16T12:30:05Z", "rejected", "penny frenzy, chasing"),
            idea("2", "BASE", "2026-10-15", "2026-10-16T12:30:06Z", "rejected", "not shortable"),
            idea("3", "PULL", "2026-10-16", "2026-10-19T12:30:05Z", "open", ""),
        ]})
        .to_string();
        let report = crate::dryrun::compare::run_compare(&log, &body).unwrap();
        assert!(!report.verdict.population_matches);
        assert!(!report.verdict.go_live_allowed);
        assert!(report.g1.twice.pass, "{}", report.g1.twice.detail);
        let md = report.markdown();
        assert!(md.contains("MOVR"), "{md}");
    }

    /// The run on a whole captured market at the scout's default knobs
    /// (the paper host's but for the funnel), sized like a real session: it
    /// comes out the same twice with no second-pass call, every line
    /// parses, and each session's reads stay inside the design's budget
    /// (90 a session). Prints what it measured: run alone with
    /// `--nocapture --test-threads=1` for a peak memory that is the run's.
    #[tokio::test]
    async fn the_run_on_the_captured_market() {
        let m = fakes::captured_market();
        let cfg = ScanConfig {
            run_at_et: scan_cfg().run_at_et,
            ..ScanConfig::resolve(|_| None).unwrap()
        };
        let rss_before = peak_rss_kb();
        let started_at = Instant::now();
        let (run, lines) = run_with(&m, &cfg, true, &["*:NVDA", "*:CTVA", "2026-10-15:AAPL"]).await;
        let secs = started_at.elapsed().as_secs_f64();
        let log: String = lines
            .iter()
            .map(|l| format!("{}\n", l.to_log_line().unwrap()))
            .collect();
        assert_eq!(parse_log(&log).unwrap().len(), lines.len());
        assert!(run.twice.identical, "{:?}", run.twice.differing);
        assert_eq!(run.twice.pass2_vendor_calls, 0);
        assert_eq!(run.sessions, 3);
        for s in sessions(&lines) {
            assert!(s.error.is_none(), "{s:?}");
            assert!(
                s.calls.total() <= 90,
                "{} {}: {:?}",
                s.session,
                s.funnel,
                s.calls
            );
            eprintln!(
                "{} {}: calls {:?} (total {}), candidates {}, splits undone {}, hindsight {:?}, {:.3} s",
                s.session,
                s.funnel,
                s.calls,
                s.calls.total(),
                candidates(s).len(),
                s.splits_undone.len(),
                s.ca_hindsight_excluded,
                s.secs
            );
        }
        eprintln!(
            "run: {} lines ({} forward, {} split checks), vendor calls {:?} (total {}), {:.2} s, peak RSS {:?} kB (before the run {:?} kB), log {} bytes",
            lines.len(),
            forwards(&lines).len(),
            lines.iter().filter(|l| matches!(l, Line::SplitCheck(_))).count(),
            run.calls_total,
            run.calls_total.total(),
            secs,
            run.peak_rss_kb,
            rss_before,
            log.len()
        );
    }
}
