//! `compare`: the dry run's lines ([`super::lines`]) joined with the stored
//! ideas (`GET /ideas?limit=500`, the `ideas-census` read), judged against
//! the criteria the slice-3 plan pre-registered before the run (G0 to G4),
//! and printed as the record's tables ([`Report::markdown`]).
//!
//! Every threshold, population date and keyword list is a named constant
//! below, as registered; a change to one is a new registration, made before
//! a run, never after. It reads no vendor and no database.
//!
//! The stored rows are core-api's: symbols bare, decimals as strings, and
//! no `rank_facts.funnel` on any row stored before the swing funnel shipped
//! (a missing funnel is `movers_v1`). Every number a criterion gates on is
//! recomputed here from the rows' own geometry, never taken as stated.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, TimeZone, Utc, Weekday};
use chrono_tz::America::New_York;
use rust_decimal::{Decimal, MathematicalOps};
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use contracts::idea_ops::{drop_reason, funnel};

use super::lines::{self, Calls, Fate, ForwardBar, ForwardLine, Line, RunLine, SessionLine};

const fn ymd(y: i32, m: u32, d: u32) -> NaiveDate {
    match NaiveDate::from_ymd_opt(y, m, d) {
        Some(date) => date,
        None => panic!("not a date"),
    }
}

const fn hm(h: u32, m: u32) -> NaiveTime {
    match NaiveTime::from_hms_opt(h, m, 0) {
        Some(t) => t,
        None => panic!("not a time"),
    }
}

// ---------- populations ----------

/// The census sessions run from this scan date ...
pub const CENSUS_FIRST: NaiveDate = ymd(2026, 10, 2);
/// ... to this one, inclusive: the 12 sessions that posted before the
/// census. G0, G2, G3 and yield are judged on them; later sessions are
/// reported, never gated.
pub const CENSUS_LAST: NaiveDate = ymd(2026, 10, 19);
/// How many census sessions there are.
pub const CENSUS_SESSIONS: usize = 12;
/// The stored scan rows of the census sessions.
pub const CENSUS_ROWS: usize = 70;
/// Their distinct (session, symbol) pairs: OPCH and JAGX were stored twice
/// on 2026-10-06, by a post-close and a morning scan.
pub const CENSUS_PAIRS: usize = 68;
/// When the census read the stored ideas (paper-run `ideas-census`, run
/// 39505165862, 22:03Z). Its keyword tally is over the rows rejected and
/// created before this.
pub const CENSUS_READ_AT: DateTime<Utc> = ymd(2026, 10, 20).and_time(hm(22, 3)).and_utc();
/// The census's population: its rejected theses, scan and ad hoc.
pub const CENSUS_THESES: usize = 118;

// ---------- G0, faithfulness ----------

/// G0 passes when at least this many census sessions are reproduced.
pub const G0_MIN_REPRODUCED: usize = 10;
/// The scheduled scan's New York time on the paper host
/// (`IDEA_SCAN_AT_ET=08:30`, devbox overlay).
pub const SCHEDULED_POST_ET: NaiveTime = hm(8, 30);
/// A stored row belongs to the scheduled post when it was created this many
/// minutes either side of it; any other post for the session is a re-scan.
pub const POST_TOLERANCE_MINUTES: i64 = 15;
/// core-api's cooldown (`IDEA_COOLDOWN_HOURS`, default 4; no overlay sets
/// it): a symbol rejected, dismissed or submitted this many hours before a
/// post is dropped from it.
pub const COOLDOWN_HOURS: i64 = 4;
/// The statuses whose `updated_at` starts a cooldown
/// (`ideas::db::recently_closed`). Each is terminal, so `updated_at` is
/// when the row reached it.
pub const COOLDOWN_STATUSES: &[&str] = &["dismissed", "rejected", "submitted"];
/// The statuses core-api counts as open (`ideas::db::OPEN_SQL`, the partial
/// unique index): a post's candidate for a symbol with one is
/// `already_open`. Every other status is terminal.
pub const OPEN_STATUSES: &[&str] = &[
    "pending",
    "gathering",
    "ready",
    "analyzing",
    "analyzed",
    "loaded",
];
/// The stored facts compared on every stored symbol the replay also ranked
/// are equal to this many decimal places (the scout rounds to 6).
pub const FACT_DP: u32 = 6;
/// Rows created within this many seconds of each other are one post (core-
/// api inserts a post's candidates one after another, milliseconds apart).
/// Display only: it groups the re-scans the record lists.
pub const POST_GAP_SECS: i64 = 60;

/// The names G0 gives a symbol the replay walked ahead of the last stored
/// one that the live post did not carry: drops a replay cannot see.
pub mod unseen {
    /// A stored idea for it closed within the cooldown before the post.
    pub const COOLDOWN: &str = "cooldown";
    /// A stored idea for it was open and unexpired at the post.
    pub const ALREADY_OPEN: &str = "already_open";
    /// Neither: the live spread check (the replay has no quotes) or a held
    /// position (it has no positions).
    pub const SPREAD_OR_HELD: &str = "spread_or_held";
}

// ---------- G1, structural ----------

/// No swing candidate under this price (`IDEA_SWING_MIN_PRICE`'s default).
pub const G1_MIN_PRICE: Decimal = dec!(5);
/// Recomputed reward to risk, `|target_ref - price| / |price -
/// invalidation|`, at least this (the gate's floor).
pub const G1_MIN_RR: Decimal = dec!(1.5);
/// `|level - price| / price` at most this (the manager's 5% entry zone).
pub const G1_MAX_LEVEL_DIST: Decimal = dec!(0.05);
/// `|price - invalidation|` at least this many `structure.atr14` (the
/// gate's noise stop).
pub const G1_MIN_STOP_ATR: Decimal = dec!(0.5);
/// The swing funnel writes `price`, `setup.level`, `setup.invalidation`,
/// `setup.target_ref` and `structure.atr14` rounded to 6 dp (`scan::r6`),
/// each within 5e-7 of the value it admitted on. A difference of two of
/// them (the risk `|price - invalidation|`, the reward `|target_ref -
/// price|`, the level's distance `|level - price|`) is therefore within
/// this of the funnel's own, and G1 judges each limit up to it: a candidate
/// the funnel admitted exactly on a limit is never failed for its rounding.
pub const G1_DIFF_ROUNDING: Decimal = dec!(0.000001);
/// The stop check's allowance on the risk: [`G1_DIFF_ROUNDING`] for the
/// risk and the ATR's whole 5e-7 (the 0.5 multiple carries half of it).
/// The stop fails only when `risk + this < 0.5 x atr14`.
pub const G1_STOP_ROUNDING: Decimal = dec!(0.0000015);
/// A stated `geometry_rr` is itself rounded to 6 dp: within this of the
/// funnel's own reward to risk.
pub const G1_STATED_ROUNDING: Decimal = dec!(0.0000005);
/// No listed corporate action dated this many days before the session ...
pub const G1_CA_LOOKBACK_DAYS: i64 = 30;
/// ... to this many after it, where the feed answered.
pub const G1_CA_LOOKAHEAD_DAYS: i64 = 20;
/// The merger kinds: one whose acquirer is among its own symbols is a fund
/// reorganization, which the rule skips (operator, 2026-10-23).
pub const MERGER_KINDS: &[&str] = &["cash_merger", "stock_merger", "stock_and_cash_merger"];

/// The G1 checks, by the name a violation carries.
pub mod check {
    pub const PRICE_BELOW_FLOOR: &str = "price_below_floor";
    pub const SHORT_NOT_SHORTABLE: &str = "short_hint_not_shortable";
    pub const NO_SETUP: &str = "no_setup";
    pub const RR_BELOW_FLOOR: &str = "rr_below_floor";
    pub const LEVEL_TOO_FAR: &str = "level_too_far";
    pub const STOP_TOO_TIGHT: &str = "stop_too_tight";
    pub const CORPORATE_ACTION_IN_WINDOW: &str = "corporate_action_in_window";
    pub const UNREADABLE: &str = "unreadable_facts";
}

// ---------- G2, exclusion recall ----------

/// List A, the census's own keywords: case-insensitive substrings over
/// `status_reason`, any of them. These are the only lists found that
/// reproduce the census's published counts over its 118 theses
/// (16/32/33/51). They gate G2.
pub const LIST_A_CORPORATE_ACTION: &[&str] = &["spin", "split", "merger", "offer", "pinned"];
pub const LIST_A_NOT_SHORTABLE: &[&str] =
    &["not shortable", "shorting is off", "cannot be shorted"];
pub const LIST_A_ILLIQUID: &[&str] = &["illiquid", "thin", "frenzy", "penny", "micro-cap", "pump"];
pub const LIST_A_EXTENDED: &[&str] = &["extend", "chas", "exhaust", "overbought"];

/// The census's published count per category over its 118 theses.
pub const CENSUS_COUNT_CORPORATE_ACTION: usize = 16;
pub const CENSUS_COUNT_NOT_SHORTABLE: usize = 32;
pub const CENSUS_COUNT_ILLIQUID: usize = 33;
pub const CENSUS_COUNT_EXTENDED: usize = 51;

/// The recall each category needs.
pub const G2_MIN_RECALL_CORPORATE_ACTION: Decimal = dec!(0.90);
pub const G2_MIN_RECALL_NOT_SHORTABLE: Decimal = dec!(1);
pub const G2_MIN_RECALL_ILLIQUID: Decimal = dec!(0.80);
pub const G2_MIN_RECALL_EXTENDED: Decimal = dec!(0.70);

/// One pattern of list B (map_stored (B)): a regex's word-bounded phrase,
/// spelled out without a regex engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pattern {
    /// `\b`, then one word from each slot, joined, then `\b` when
    /// `bounded` (an empty word is the regex's optional group).
    Words {
        slots: &'static [&'static [&'static str]],
        bounded: bool,
    },
    /// `\$[\d.,]+[BMK]? take(over|out)\b`: a dollar-priced takeover.
    DollarTakeover,
}

const fn words(slots: &'static [&'static [&'static str]]) -> Pattern {
    Pattern::Words {
        slots,
        bounded: true,
    }
}

const fn prefix(slots: &'static [&'static [&'static str]]) -> Pattern {
    Pattern::Words {
        slots,
        bounded: false,
    }
}

/// List B, the intent lists (word-bounded, case-insensitive): printed
/// beside list A, never gated. Each entry is one of map_stored (B)'s
/// regexes.
pub const LIST_B_CORPORATE_ACTION: &[Pattern] = &[
    words(&[&["spin"], &["-", ""], &["off"]]),
    words(&[&["post-spin"]]),
    words(&[&["reverse", "stock"], &[" split"], &["", "s"]]),
    prefix(&[&["merger"], &["-", " "], &["arb"]]),
    words(&[&["merger "], &["agreement", "offer"]]),
    words(&[&["cash", "pending"], &[" take"], &["over", "out"]]),
    Pattern::DollarTakeover,
    words(&[&["take-private"]]),
    words(&[&["", "all-"], &["cash "], &["offer", "bid"]]),
    words(&[&["tender offer"]]),
    words(&[&["pinned "], &["to", "at"]]),
];
pub const LIST_B_NOT_SHORTABLE: &[Pattern] = &[
    words(&[&["not shortable"]]),
    words(&[&["non-shortable"]]),
    words(&[&["unshortable"]]),
    words(&[&["can"], &["not", "'t"], &[" be shorted"]]),
    words(&[
        &["short"],
        &["", "ing"],
        &[" is "],
        &["impossible", "off the table", "ruled out"],
    ]),
    words(&[&["hard to borrow"]]),
];
pub const LIST_B_ILLIQUID: &[Pattern] = &[
    prefix(&[&["illiquid"]]),
    prefix(&[
        &["thin"],
        &["", "ly"],
        &[" ", "-"],
        &["trad", "float", "volume", "liquidity", "premarket", "book"],
    ]),
    words(&[&["volume is thin"]]),
    words(&[&["frenzy"]]),
    words(&[&["penny"]]),
    words(&[&["micro"], &["-", ""], &["cap"], &["", "s"]]),
    words(&[&["nano"], &["-", ""], &["cap"], &["", "s"]]),
    prefix(&[&["pump"]]),
    words(&[&["unknown", "unclear"], &[" liquidity"]]),
    prefix(&[
        &["liquidity "],
        &["is", "data"],
        &[" "],
        &["unknown", "unclear", "conflict"],
    ]),
];
pub const LIST_B_EXTENDED: &[Pattern] = &[
    words(&[&["", "over"], &["extended"]]),
    words(&[&["chas"], &["e", "es", "ed", "ing"]]),
    words(&[&["exhaust"], &["", "ed", "ion"]]),
    words(&[&["overbought"]]),
    words(&[&["stretched"]]),
    words(&[&["parabolic"]]),
];

/// The named cases the record prints for both funnels, every session, with
/// the rule that caught each (the design's list): CTVA's spin-off; the
/// 2026-10-19 reverse splits (AMTD, CAPS, FRGT, GP, INNI, OBAI); SDEV, VEEA
/// and NXL; and the announced cash takeovers the feed does not list (SLN,
/// PTC, OPCH, PCRX, BMBL).
pub const NAMED_CASES: &[&str] = &[
    "CTVA", "AMTD", "CAPS", "FRGT", "GP", "INNI", "OBAI", "SDEV", "VEEA", "NXL", "SLN", "PTC",
    "OPCH", "PCRX", "BMBL",
];

// ---------- G3, the pool ----------

/// Median |change_pct| of the swing candidates at most this (census 22.8).
pub const G3_MAX_MEDIAN_ABS_CHANGE_PCT: Decimal = dec!(6);
/// Median price at least this.
pub const G3_MIN_MEDIAN_PRICE: Decimal = dec!(10);
/// Every candidate's dollar volume at least this.
pub const G3_MIN_DOLLAR_VOLUME: Decimal = dec!(20000000);
/// The share of candidates whose symbol is among the census rows' at most
/// this.
pub const G3_MAX_OVERLAP_SHARE: Decimal = dec!(0.10);
/// Distinct symbols over candidates at least this.
pub const G3_MIN_DISTINCT_SHARE: Decimal = dec!(0.60);
/// G3's metrics pass when at least this many of the five do.
pub const G3_MIN_METRICS: usize = 4;
/// Yield: at least [`YIELD_SOME`] candidates on at least
/// [`YIELD_SOME_SESSIONS`] census sessions, ...
pub const YIELD_SOME: usize = 3;
pub const YIELD_SOME_SESSIONS: usize = 10;
/// ... at least one on every census session, ...
pub const YIELD_ANY: usize = 1;
/// ... and [`YIELD_FULL`] on at least [`YIELD_FULL_SESSIONS`].
pub const YIELD_FULL: usize = 5;
pub const YIELD_FULL_SESSIONS: usize = 6;

// ---------- G4, hindsight (reported, never gated) ----------

/// The target: this many ATRs in the side's favour from the session close.
pub const G4_TARGET_ATR: Decimal = dec!(1.5);
/// The stop: this many against. A session touching both counts as the stop.
pub const G4_STOP_ATR: Decimal = dec!(1.0);
/// The window, in following sessions.
pub const G4_WINDOW: usize = 5;
/// The 95% band's z.
pub const G4_Z: Decimal = dec!(1.96);

// ---------- operations (reported) ----------

/// Vendor calls per (session, funnel) scan at most this.
pub const OPS_MAX_CALLS: u64 = 90;
/// Seconds per (session, funnel) scan at most this.
pub const OPS_MAX_SECS: f64 = 60.0;

/// The census scenario's markers around the body in a job log.
pub const IDEAS_BODY_BEGIN: &str = "IDEAS_BODY_BEGIN";
pub const IDEAS_BODY_END: &str = "IDEAS_BODY_END";

// ---------- errors ----------

#[derive(Debug, thiserror::Error)]
pub enum CompareError {
    #[error(transparent)]
    Line(#[from] lines::LineError),
    #[error("the log has no `{}` lines", lines::PREFIX.trim_end())]
    NoLines,
    #[error("two session lines for {session} {funnel}")]
    DuplicateSession { session: NaiveDate, funnel: String },
    #[error("session {session} {funnel}: req: {source}")]
    Req {
        session: NaiveDate,
        funnel: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("session {session} {funnel}: req.scan_date is {scan_date}")]
    ScanDate {
        session: NaiveDate,
        funnel: String,
        scan_date: NaiveDate,
    },
    #[error("session {session} {funnel}: candidate {symbol}: rank_facts: {source}")]
    CandidateFacts {
        session: NaiveDate,
        funnel: String,
        symbol: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("the ideas body: {0}")]
    IdeasBody(String),
    #[error("idea {id}: rank_facts: {source}")]
    IdeaFacts {
        id: String,
        #[source]
        source: serde_json::Error,
    },
}

// ---------- inputs ----------

/// One stored idea, as `GET /ideas` returns it (`IdeaView`): only the
/// fields compare reads; the rest are ignored.
#[derive(Debug, Clone, Deserialize)]
struct StoredIdea {
    id: String,
    symbol: String,
    origin: String,
    #[serde(default)]
    scan_date: Option<NaiveDate>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    rank_score: Option<Decimal>,
    #[serde(default)]
    rank_facts: Option<Value>,
    status: String,
    #[serde(default)]
    status_reason: Option<String>,
    expires_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
struct IdeasBody {
    ideas: Vec<StoredIdea>,
}

/// A stored idea with its facts read.
#[derive(Debug, Clone)]
struct Idea {
    raw: StoredIdea,
    /// Bare, uppercase as stored.
    symbol: String,
    funnel: String,
    facts: MoversFacts,
}

impl Idea {
    fn is_scan(&self) -> bool {
        self.raw.origin == "scan"
    }

    /// The census counts a rejected row's reason as its thesis; a failed
    /// row (PSKY's "unknown to the broker") has none.
    fn thesis(&self) -> Option<&str> {
        (self.raw.status == "rejected")
            .then_some(self.raw.status_reason.as_deref())
            .flatten()
    }

    fn label(&self) -> String {
        match self.raw.scan_date {
            Some(s) => format!("{}@{}", self.symbol, s),
            None => self.symbol.clone(),
        }
    }
}

/// The facts compare reads from a movers candidate's `rank_facts` (and the
/// shared ones of a swing candidate's): decimals as strings.
#[derive(Debug, Clone, Default, Deserialize)]
struct MoversFacts {
    #[serde(default)]
    funnel: Option<String>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    price: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    change_pct: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    volume: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    composite: Option<Decimal>,
    #[serde(default)]
    is_top_mover: Option<bool>,
    #[serde(default)]
    signals: Option<MoversSignals>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct MoversSignals {
    #[serde(default, with = "rust_decimal::serde::str_option")]
    atr_14_pct: Option<Decimal>,
}

impl MoversFacts {
    fn atr_pct(&self) -> Option<Decimal> {
        self.signals.as_ref().and_then(|s| s.atr_14_pct)
    }
}

/// The facts G1, G3 and G4 read from a swing candidate's `rank_facts`.
#[derive(Debug, Clone, Default, Deserialize)]
struct SwingFacts {
    #[serde(default, with = "rust_decimal::serde::str_option")]
    price: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    change_pct: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    dollar_volume: Option<Decimal>,
    #[serde(default)]
    setup: Option<SetupFacts>,
    #[serde(default)]
    structure: Option<StructureFacts>,
    #[serde(default)]
    shortable: Option<bool>,
    #[serde(default)]
    corporate_actions: Option<Vec<ActionFacts>>,
    #[serde(default)]
    exclusions_checked: Option<ExclusionsChecked>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct SetupFacts {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    direction: Option<String>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    level: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    invalidation: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    target_ref: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    geometry_rr: Option<Decimal>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct StructureFacts {
    #[serde(default, with = "rust_decimal::serde::str_option")]
    atr14: Option<Decimal>,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    atr_pct: Option<Decimal>,
}

#[derive(Debug, Clone, Deserialize)]
struct ActionFacts {
    kind: String,
    date: NaiveDate,
    #[serde(default)]
    symbols: Vec<String>,
    /// Slice 3 adds it; a line without it is read as no acquirer.
    #[serde(default)]
    acquirer: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ExclusionsChecked {
    #[serde(default)]
    corporate_actions: bool,
}

/// One candidate of a session line's request.
#[derive(Debug, Clone, Deserialize)]
struct CandidateView {
    symbol: String,
    #[serde(default)]
    direction_hint: Option<String>,
    #[serde(with = "rust_decimal::serde::str")]
    rank_score: Decimal,
    #[serde(default)]
    rank_facts: Value,
}

#[derive(Debug, Deserialize)]
struct ReqView {
    scan_date: NaiveDate,
    #[serde(default)]
    candidates: Vec<CandidateView>,
}

/// A candidate with its facts read, both ways (each funnel reads its own).
#[derive(Debug, Clone)]
struct Cand {
    symbol: String,
    hint: Option<String>,
    rank_score: Decimal,
    movers: MoversFacts,
    swing: SwingFacts,
}

/// One session line with its candidates read; `cands` is `None` when the
/// funnel failed.
#[derive(Debug, Clone)]
struct Scan {
    line: SessionLine,
    cands: Option<Vec<Cand>>,
}

impl Scan {
    fn position(&self, symbol: &str) -> Option<usize> {
        self.cands.as_ref()?.iter().position(|c| c.symbol == symbol)
    }

    fn cand(&self, symbol: &str) -> Option<&Cand> {
        self.cands.as_ref()?.iter().find(|c| c.symbol == symbol)
    }

    /// The first `top_n`: what the live scan would have posted.
    fn posted(&self) -> &[Cand] {
        match &self.cands {
            Some(c) => &c[..c.len().min(self.line.top_n)],
            None => &[],
        }
    }

    fn error_text(&self) -> Option<String> {
        if self.cands.is_some() {
            return None;
        }
        Some(match &self.line.error {
            Some(e) => match e.status {
                Some(s) => format!("failed: {} {} {s}", e.source, e.kind),
                None => format!("failed: {} {}", e.source, e.kind),
            },
            None => "failed".to_string(),
        })
    }
}

/// The run's lines, indexed.
#[derive(Debug, Default)]
struct Run {
    scans: BTreeMap<(NaiveDate, String), Scan>,
    forwards: BTreeMap<(NaiveDate, String), ForwardLine>,
    run: Option<RunLine>,
    split_checks: Vec<lines::SplitCheckLine>,
}

impl Run {
    fn index(all: Vec<Line>) -> Result<Self, CompareError> {
        let mut run = Run::default();
        for line in all {
            match line {
                Line::Session(s) => {
                    let key = (s.session, s.funnel.clone());
                    if run.scans.contains_key(&key) {
                        return Err(CompareError::DuplicateSession {
                            session: s.session,
                            funnel: s.funnel,
                        });
                    }
                    let scan = read_scan(s)?;
                    run.scans.insert(key, scan);
                }
                Line::Forward(f) => {
                    run.forwards
                        .insert((f.session, bare(&f.symbol).to_string()), f);
                }
                Line::Run(r) => run.run = Some(r),
                Line::SplitCheck(c) => run.split_checks.push(c),
            }
        }
        Ok(run)
    }

    fn scan(&self, session: NaiveDate, funnel: &str) -> Option<&Scan> {
        self.scans.get(&(session, funnel.to_string()))
    }

    fn sessions(&self) -> BTreeSet<NaiveDate> {
        self.scans.keys().map(|(s, _)| *s).collect()
    }

    fn forward(&self, session: NaiveDate, symbol: &str) -> Option<&ForwardLine> {
        self.forwards.get(&(session, symbol.to_string()))
    }
}

fn read_scan(line: SessionLine) -> Result<Scan, CompareError> {
    let Some(req) = &line.req else {
        return Ok(Scan { line, cands: None });
    };
    let req: ReqView = serde_json::from_value(req.clone()).map_err(|source| CompareError::Req {
        session: line.session,
        funnel: line.funnel.clone(),
        source,
    })?;
    if req.scan_date != line.session {
        return Err(CompareError::ScanDate {
            session: line.session,
            funnel: line.funnel.clone(),
            scan_date: req.scan_date,
        });
    }
    let mut cands = Vec::with_capacity(req.candidates.len());
    for c in req.candidates {
        let symbol = bare(&c.symbol).to_string();
        let err = |source| CompareError::CandidateFacts {
            session: line.session,
            funnel: line.funnel.clone(),
            symbol: symbol.clone(),
            source,
        };
        let movers = serde_json::from_value(c.rank_facts.clone()).map_err(err)?;
        let swing = serde_json::from_value(c.rank_facts).map_err(err)?;
        cands.push(Cand {
            symbol,
            hint: c.direction_hint,
            rank_score: c.rank_score,
            movers,
            swing,
        });
    }
    Ok(Scan {
        line,
        cands: Some(cands),
    })
}

/// The stored ideas: the raw body, or a job log of the census scenario with
/// the body between its markers.
fn read_ideas(text: &str) -> Result<Vec<Idea>, CompareError> {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    let body = if trimmed.starts_with('{') {
        trimmed.to_string()
    } else {
        let mut inside = false;
        let mut body = Vec::new();
        for raw in text.lines() {
            let line = lines::strip_log_prefix(raw).trim_end();
            match line {
                IDEAS_BODY_BEGIN => inside = true,
                IDEAS_BODY_END if inside => break,
                _ if inside => body.push(line),
                _ => {}
            }
        }
        if body.is_empty() {
            return Err(CompareError::IdeasBody(format!(
                "neither a JSON body nor a log with {IDEAS_BODY_BEGIN}"
            )));
        }
        body.join("\n")
    };
    let parsed: IdeasBody =
        serde_json::from_str(&body).map_err(|e| CompareError::IdeasBody(e.to_string()))?;
    parsed
        .ideas
        .into_iter()
        .map(|raw| {
            let facts: MoversFacts = match &raw.rank_facts {
                Some(v) => {
                    serde_json::from_value(v.clone()).map_err(|source| CompareError::IdeaFacts {
                        id: raw.id.clone(),
                        source,
                    })?
                }
                None => MoversFacts::default(),
            };
            Ok(Idea {
                symbol: bare(&raw.symbol).to_string(),
                funnel: facts
                    .funnel
                    .clone()
                    .unwrap_or_else(|| funnel::MOVERS_V1.to_string()),
                facts,
                raw,
            })
        })
        .collect()
}

// ---------- small helpers ----------

/// A symbol without the platform's `.US` suffix: core-api stores bare ones.
fn bare(s: &str) -> &str {
    s.strip_suffix(".US").unwrap_or(s)
}

fn next_weekday(d: NaiveDate) -> NaiveDate {
    let mut day = d.succ_opt().unwrap_or(d);
    while matches!(day.weekday(), Weekday::Sat | Weekday::Sun) {
        day = day.succ_opt().unwrap_or(day);
    }
    day
}

fn weekdays(from: NaiveDate, to: NaiveDate) -> Vec<NaiveDate> {
    from.iter_days()
        .take_while(|d| *d <= to)
        .filter(|d| !matches!(d.weekday(), Weekday::Sat | Weekday::Sun))
        .collect()
}

/// `day` at `time` in New York, as UTC (the earlier instant on a repeated
/// hour; 08:30 never is one).
fn ny(day: NaiveDate, time: NaiveTime) -> Option<DateTime<Utc>> {
    New_York
        .from_local_datetime(&day.and_time(time))
        .earliest()
        .map(|t| t.with_timezone(&Utc))
}

fn show(d: Decimal) -> String {
    d.normalize().to_string()
}

fn show_opt(d: Option<Decimal>) -> String {
    d.map_or_else(|| "null".to_string(), show)
}

/// A share (0.9) as a percent, one decimal (90%).
fn pct(share: Decimal) -> String {
    format!("{}%", (share * dec!(100)).round_dp(1).normalize())
}

fn ratio(n: usize, d: usize) -> Option<Decimal> {
    (d > 0).then(|| Decimal::from(n) / Decimal::from(d))
}

fn median(mut v: Vec<Decimal>) -> Option<Decimal> {
    v.sort();
    let n = v.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(v[n / 2]),
        _ => Some((v[n / 2 - 1] + v[n / 2]) / dec!(2)),
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_open(status: &str) -> bool {
    OPEN_STATUSES.contains(&status)
}

/// A replay's drop reasons as G0 names them. Two read an input that is not
/// the scan morning's: the news (bounded at the scan's `now`, but not
/// necessarily what the vendor then held) and the earnings calendar (read
/// today, a past window's dates as they finally stood). A miss for either
/// stays a miss; the name says where it came from.
fn reasons_text(reasons: &[String]) -> String {
    reasons
        .iter()
        .map(|r| {
            if r == drop_reason::NO_RECENT_NEWS {
                format!("{r} (news differs)")
            } else if r == drop_reason::EARNINGS_BLACKOUT {
                format!("{r} (today's calendar)")
            } else {
                r.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

// ---------- the stored side ----------

/// The stored ideas, with the census rows picked out.
struct Stored {
    ideas: Vec<Idea>,
    /// Indexes into `ideas`: the scan rows of the census sessions.
    census: Vec<usize>,
}

impl Stored {
    fn new(ideas: Vec<Idea>) -> Self {
        let mut census: Vec<usize> = ideas
            .iter()
            .enumerate()
            .filter(|(_, i)| i.is_scan())
            .filter(|(_, i)| {
                i.raw
                    .scan_date
                    .is_some_and(|s| (CENSUS_FIRST..=CENSUS_LAST).contains(&s))
            })
            .map(|(n, _)| n)
            .collect();
        // By session, then as posted (the body is newest first).
        census.sort_by_key(|&n| (ideas[n].raw.scan_date, ideas[n].raw.created_at));
        Self { ideas, census }
    }

    fn census_rows(&self) -> impl Iterator<Item = &Idea> {
        self.census.iter().map(|&n| &self.ideas[n])
    }

    /// The stored scan rows of `session` for `funnel`.
    fn session_rows(&self, session: NaiveDate, funnel: &str) -> Vec<&Idea> {
        self.ideas
            .iter()
            .filter(|i| i.is_scan() && i.raw.scan_date == Some(session) && i.funnel == funnel)
            .collect()
    }

    /// What a live post at `post` would have dropped `symbol` for in
    /// core-api, from the stored ideas of any origin: `cooldown`
    /// (`recently_closed`: rejected, dismissed or submitted within
    /// [`COOLDOWN_HOURS`] before), else `already_open` (an open idea,
    /// unexpired, created before), else `spread_or_held`.
    fn unseen_drop(&self, symbol: &str, post: DateTime<Utc>) -> &'static str {
        let since = post - Duration::hours(COOLDOWN_HOURS);
        let mine = || self.ideas.iter().filter(|i| i.symbol == symbol);
        let cooled = mine().any(|i| {
            COOLDOWN_STATUSES.contains(&i.raw.status.as_str())
                && since <= i.raw.updated_at
                && i.raw.updated_at <= post
        });
        if cooled {
            return unseen::COOLDOWN;
        }
        // Open at the post: created before it, and either still open or
        // closed after it (a terminal row is never updated again, so its
        // `updated_at` is when it closed); and not yet expired.
        let open = mine().any(|i| {
            i.raw.created_at < post
                && (is_open(&i.raw.status) || i.raw.updated_at > post)
                && i.raw.expires_at > post
        });
        if open {
            unseen::ALREADY_OPEN
        } else {
            unseen::SPREAD_OR_HELD
        }
    }
}

// ---------- the report ----------

/// Everything `compare` found, judged. [`Report::markdown`] prints it as the
/// record's tables.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub verdict: Verdict,
    pub population: Population,
    pub run: Option<RunLine>,
    pub g0: G0,
    pub g1: G1,
    pub g2: G2,
    pub g3: G3,
    /// G1's corporate-action clause, G3 and yield again, without the swing
    /// candidates an action listed ahead names: reported, never gated.
    pub listed_ahead: ListedAheadSensitivity,
    pub g4: G4,
    pub ops: Ops,
    pub splits: Splits,
    pub top5: Vec<Top5>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Verdict {
    /// The stored ideas hold exactly the pre-registered population; G0, G2
    /// and G3 are judged on it, so a different one judges nothing.
    pub population_matches: bool,
    pub g0: bool,
    pub g1: bool,
    pub g2: bool,
    pub g3: bool,
    /// The go-live PR may be opened: G0 to G3 pass on the pre-registered
    /// population. G4 never gates.
    pub go_live_allowed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Population {
    /// Census sessions with stored rows.
    pub sessions: usize,
    pub rows: usize,
    pub pairs: usize,
    /// Rows with a thesis (rejected), which G2 classifies.
    pub theses: usize,
    /// Rows without one.
    pub unclassified: Vec<String>,
    pub matches: bool,
}

/// G0, faithfulness: the movers replay against the stored posted sets.
#[derive(Debug, Clone, Serialize)]
pub struct G0 {
    pub pass: bool,
    /// Census sessions reproduced.
    pub reproduced: usize,
    pub sessions: Vec<G0Session>,
    pub movers: MoversAgreement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum G0Outcome {
    /// The replay's five are the stored set.
    Exact,
    /// Every stored symbol is in the walk in the stored order, and every
    /// symbol walked ahead of the last stored one is named.
    Aligned,
    Miss,
    /// No movers line, or the funnel failed.
    NoReplay,
    /// No scheduled post is stored (a session after the census).
    NoStoredSet,
}

impl G0Outcome {
    pub fn reproduced(self) -> bool {
        matches!(self, G0Outcome::Exact | G0Outcome::Aligned)
    }

    fn as_str(self) -> &'static str {
        match self {
            G0Outcome::Exact => "reproduced (exact)",
            G0Outcome::Aligned => "reproduced (aligned)",
            G0Outcome::Miss => "MISS",
            G0Outcome::NoReplay => "MISS (no replay)",
            G0Outcome::NoStoredSet => "no stored set",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct G0Session {
    pub session: NaiveDate,
    /// A census session (judged), or a later one (reported).
    pub gated: bool,
    /// The scheduled post's time: its first stored row's `created_at`.
    pub post_at: Option<DateTime<Utc>>,
    /// The scheduled post's stored symbols, by stored `rank_score`.
    pub stored: Vec<String>,
    pub replay_top: Vec<String>,
    pub replay_walk: Vec<String>,
    pub outcome: G0Outcome,
    /// Symbols the replay walked ahead of the last stored one that the post
    /// did not carry, each with its [`unseen`] name.
    pub named: Vec<Named>,
    /// What made a miss, symbol by symbol.
    pub causes: Vec<String>,
    pub fact_mismatches: Vec<FactMismatch>,
    /// The session's other posts.
    pub rescans: Vec<Post>,
    /// The later splits the replay undid on the stored and walked symbols
    /// (`symbol ex-date xfactor`): where a price or volume mismatch would
    /// come from.
    pub splits_undone: Vec<String>,
    pub replay_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Named {
    pub symbol: String,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct FactMismatch {
    pub symbol: String,
    pub field: &'static str,
    pub stored: String,
    pub replay: String,
    /// Where to look: `split`, `bars window` or `movers`.
    pub hint: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct Post {
    pub at: DateTime<Utc>,
    pub symbols: Vec<String>,
}

/// The stored `is_top_mover` against the reconstructed movers list.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MoversAgreement {
    pub scheduled_agree: usize,
    pub scheduled_total: usize,
    pub rescan_agree: usize,
    pub rescan_total: usize,
    pub mismatches: Vec<String>,
}

/// G1, structural, over every swing candidate of every session run.
#[derive(Debug, Clone, Serialize)]
pub struct G1 {
    pub pass: bool,
    pub sessions: usize,
    pub sessions_failed: Vec<String>,
    pub candidates: usize,
    pub short_hints: usize,
    /// Candidates whose corporate actions were checked (the feed answered).
    pub ca_checked: usize,
    pub violations: Vec<Violation>,
    /// Stated `geometry_rr` against the recomputed one, further apart than
    /// the rounding of its inputs allows ([`rr_flag_bound`]): flagged, not
    /// gated.
    pub rr_flags: Vec<RrFlag>,
    pub twice: TwiceCheck,
}

impl G1 {
    /// `not judged: N sessions failed` when a swing session failed every
    /// try: G1 holds on every session run, and a failed one was never
    /// checked, so G1 does not pass.
    pub fn not_judged(&self) -> Option<String> {
        let n = self.sessions_failed.len();
        (n > 0).then(|| {
            format!(
                "not judged: {n} session{} failed",
                if n == 1 { "" } else { "s" }
            )
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Violation {
    pub session: NaiveDate,
    pub symbol: String,
    pub check: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RrFlag {
    pub session: NaiveDate,
    pub symbol: String,
    pub stated: Decimal,
    pub recomputed: Decimal,
}

#[derive(Debug, Clone, Serialize)]
pub struct TwiceCheck {
    pub pass: bool,
    pub detail: String,
}

/// The census's categories G2 judges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    CorporateAction,
    NotShortable,
    Illiquid,
    Extended,
}

impl Category {
    pub const ALL: [Category; 4] = [
        Category::CorporateAction,
        Category::NotShortable,
        Category::Illiquid,
        Category::Extended,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::CorporateAction => "corporate action",
            Category::NotShortable => "not shortable (as a short)",
            Category::Illiquid => "illiquid / penny / frenzy",
            Category::Extended => "extended / chasing",
        }
    }

    pub fn list_a(self) -> &'static [&'static str] {
        match self {
            Category::CorporateAction => LIST_A_CORPORATE_ACTION,
            Category::NotShortable => LIST_A_NOT_SHORTABLE,
            Category::Illiquid => LIST_A_ILLIQUID,
            Category::Extended => LIST_A_EXTENDED,
        }
    }

    pub fn list_b(self) -> &'static [Pattern] {
        match self {
            Category::CorporateAction => LIST_B_CORPORATE_ACTION,
            Category::NotShortable => LIST_B_NOT_SHORTABLE,
            Category::Illiquid => LIST_B_ILLIQUID,
            Category::Extended => LIST_B_EXTENDED,
        }
    }

    pub fn min_recall(self) -> Decimal {
        match self {
            Category::CorporateAction => G2_MIN_RECALL_CORPORATE_ACTION,
            Category::NotShortable => G2_MIN_RECALL_NOT_SHORTABLE,
            Category::Illiquid => G2_MIN_RECALL_ILLIQUID,
            Category::Extended => G2_MIN_RECALL_EXTENDED,
        }
    }

    pub fn census_count(self) -> usize {
        match self {
            Category::CorporateAction => CENSUS_COUNT_CORPORATE_ACTION,
            Category::NotShortable => CENSUS_COUNT_NOT_SHORTABLE,
            Category::Illiquid => CENSUS_COUNT_ILLIQUID,
            Category::Extended => CENSUS_COUNT_EXTENDED,
        }
    }

    /// List A: any keyword as a case-insensitive substring.
    pub fn in_list_a(self, thesis: &str) -> bool {
        let t = thesis.to_lowercase();
        self.list_a().iter().any(|k| t.contains(k))
    }

    /// List B: any pattern, word-bounded, case-insensitive.
    pub fn in_list_b(self, thesis: &str) -> bool {
        let t = thesis.to_lowercase();
        self.list_b().iter().any(|p| p.is_in(&t))
    }
}

impl Pattern {
    /// Whether the pattern occurs in `text`, which is already lowercase.
    pub fn is_in(&self, text: &str) -> bool {
        match self {
            Pattern::Words { slots, bounded } => {
                expand(slots).iter().any(|w| has_word(text, w, *bounded))
            }
            Pattern::DollarTakeover => has_dollar_takeover(text),
        }
    }
}

/// Every phrase a pattern's slots spell: one word from each, in order.
fn expand(slots: &[&[&str]]) -> Vec<String> {
    slots.iter().fold(vec![String::new()], |acc, slot| {
        acc.iter()
            .flat_map(|head| slot.iter().map(move |w| format!("{head}{w}")))
            .collect()
    })
}

/// `phrase` in `text` starting at a word boundary, and ending at one when
/// `bounded`.
fn has_word(text: &str, phrase: &str, bounded: bool) -> bool {
    text.match_indices(phrase).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + phrase.len()..].chars().next();
        before.is_none_or(|c| !is_word(c)) && (!bounded || after.is_none_or(|c| !is_word(c)))
    })
}

/// `\$[\d.,]+[bmk]? take(over|out)\b` over lowercase `text`.
fn has_dollar_takeover(text: &str) -> bool {
    text.match_indices('$').any(|(i, _)| {
        let rest = &text[i + 1..];
        let n = rest
            .bytes()
            .take_while(|b| b.is_ascii_digit() || *b == b'.' || *b == b',')
            .count();
        if n == 0 {
            return false;
        }
        let rest = &rest[n..];
        let rest = rest.strip_prefix(['b', 'm', 'k']).unwrap_or(rest);
        [" takeover", " takeout"].iter().any(|tail| {
            rest.strip_prefix(tail)
                .is_some_and(|after| after.chars().next().is_none_or(|c| !is_word(c)))
        })
    })
}

/// G2, exclusion recall over the census rows.
#[derive(Debug, Clone, Serialize)]
pub struct G2 {
    pub pass: bool,
    pub categories: Vec<G2Category>,
    pub named: Vec<NamedCase>,
}

#[derive(Debug, Clone, Serialize)]
pub struct G2Category {
    pub category: Category,
    pub min_recall: Decimal,
    /// Gating.
    pub list_a: Recall,
    /// Printed beside it.
    pub list_b: Recall,
    pub pass: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Recall {
    pub rows: usize,
    pub pairs: usize,
    pub handled: usize,
    pub recall: Option<Decimal>,
    pub members: Vec<Member>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Member {
    pub row: String,
    pub handled: bool,
    /// The swing funnel's fate for it at its session.
    pub swing: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NamedCase {
    pub symbol: String,
    pub session: NaiveDate,
    pub movers: String,
    pub swing: String,
}

/// G3, the pool: the swing candidates of the census sessions.
#[derive(Debug, Clone, Serialize)]
pub struct G3 {
    pub pass: bool,
    pub metrics_pass: bool,
    pub yield_pass: bool,
    pub candidates: usize,
    pub metrics: Vec<Metric>,
    pub yield_checks: Vec<Metric>,
    /// Every session's candidate count; only census ones gate.
    pub per_session: Vec<YieldRow>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Metric {
    pub name: &'static str,
    pub value: String,
    pub needs: String,
    pub pass: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct YieldRow {
    pub session: NaiveDate,
    pub gated: bool,
    pub candidates: usize,
    pub error: Option<String>,
}

/// "If Alpaca had listed them by the scan morning": the replay answers the
/// swing funnel's corporate actions as processed by the scan day (decision
/// 8), a lower bound of what the live scan saw. A merger processed later
/// was unseeable then, but any other kind may have been listed ahead
/// (`SessionLine::ca_listed_ahead`), and a live scan that saw one would not
/// have posted the candidate it names. G1's corporate-action clause, G3 and
/// yield, with those candidates removed (the one the live walk would have
/// posted in its place is not known). Reported beside the result, never
/// gated.
#[derive(Debug, Clone, Serialize)]
pub struct ListedAheadSensitivity {
    /// Every such action, by session.
    pub actions: Vec<AheadAction>,
    /// The swing candidates they name, removed below.
    pub candidates: Vec<(NaiveDate, String)>,
    /// G1's corporate-action violations as run ...
    pub g1_ca_violations: usize,
    /// ... and with those candidates removed.
    pub g1_ca_violations_removed: usize,
    /// G3 and yield with those candidates removed.
    pub g3_removed: G3,
}

#[derive(Debug, Clone, Serialize)]
pub struct AheadAction {
    pub session: NaiveDate,
    pub symbol: String,
    pub kind: String,
    pub date: NaiveDate,
    pub process_date: NaiveDate,
}

/// G4, hindsight: reported, never gated.
#[derive(Debug, Clone, Serialize)]
pub struct G4 {
    /// Swing candidates, by setup and side.
    pub swing: Vec<G4Row>,
    /// The movers replay sets (each session's first `top_n`), both ways.
    pub movers: Vec<G4Row>,
    /// The census rows, both ways.
    pub stored: Vec<G4Row>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct G4Row {
    pub group: String,
    /// Windows with an outcome: target, stop, or neither in a complete one.
    pub n: usize,
    pub target: usize,
    pub stop: usize,
    pub neither: usize,
    /// Windows short of [`G4_WINDOW`] sessions with no touch yet.
    pub incomplete: usize,
    /// No forward line, or no ATR to measure with.
    pub no_data: usize,
    pub hit_rate: Option<Decimal>,
    /// ±z·√(p(1−p)/N).
    pub band: Option<Decimal>,
}

/// How one window ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Target,
    /// The stop, or both in one session.
    Stop,
    /// A complete window with no touch.
    Neither,
    Incomplete,
    NoData,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Long,
    Short,
}

impl Side {
    fn parse(s: &str) -> Option<Side> {
        match s {
            "long" => Some(Side::Long),
            "short" => Some(Side::Short),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Side::Long => "long",
            Side::Short => "short",
        }
    }
}

/// The first touch, from the forward line's close, of the target
/// ([`G4_TARGET_ATR`]) against the stop ([`G4_STOP_ATR`]), the ATR being
/// `atr_pct` of that close (the forward bars are as fetched, one basis, so
/// the percent carries over). A session touching both is the stop.
pub fn first_touch(f: &ForwardLine, atr_pct: Option<Decimal>, side: Side) -> Outcome {
    let Some(atr_pct) = atr_pct.filter(|a| *a > Decimal::ZERO) else {
        return Outcome::NoData;
    };
    let atr = atr_pct * f.close / dec!(100);
    let (target, stop) = match side {
        Side::Long => (f.close + G4_TARGET_ATR * atr, f.close - G4_STOP_ATR * atr),
        Side::Short => (f.close - G4_TARGET_ATR * atr, f.close + G4_STOP_ATR * atr),
    };
    let touches = |b: &ForwardBar| match side {
        Side::Long => (b.high >= target, b.low <= stop),
        Side::Short => (b.low <= target, b.high >= stop),
    };
    for b in f.bars.iter().take(G4_WINDOW) {
        match touches(b) {
            (_, true) => return Outcome::Stop,
            (true, false) => return Outcome::Target,
            (false, false) => {}
        }
    }
    if f.complete && f.bars.len() >= G4_WINDOW {
        Outcome::Neither
    } else {
        Outcome::Incomplete
    }
}

impl G4Row {
    fn new(group: impl Into<String>, outcomes: &[Outcome]) -> Self {
        let mut row = G4Row {
            group: group.into(),
            ..G4Row::default()
        };
        for o in outcomes {
            match o {
                Outcome::Target => row.target += 1,
                Outcome::Stop => row.stop += 1,
                Outcome::Neither => row.neither += 1,
                Outcome::Incomplete => row.incomplete += 1,
                Outcome::NoData => row.no_data += 1,
            }
        }
        row.n = row.target + row.stop + row.neither;
        row.hit_rate = ratio(row.target, row.n);
        row.band = row.hit_rate.and_then(|p| {
            let var = p * (Decimal::ONE - p) / Decimal::from(row.n);
            var.sqrt().map(|s| (G4_Z * s).round_dp(4))
        });
        row.hit_rate = row.hit_rate.map(|p| p.round_dp(4));
        row
    }
}

/// Vendor calls and seconds per scan, and the run's peak memory.
#[derive(Debug, Clone, Serialize)]
pub struct Ops {
    pub rows: Vec<OpsRow>,
    pub over_budget: usize,
    pub peak_rss_kb: Option<u64>,
    pub secs_total: Option<f64>,
    pub calls_total: Option<Calls>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpsRow {
    pub session: NaiveDate,
    pub funnel: String,
    pub calls: Calls,
    pub secs: f64,
    pub within: bool,
    /// Swing only: actions in the query window processed after the scan
    /// day, left out of its answer (a merger among them was unseeable then;
    /// any other kind may have been listed ahead: [`ListedAheadSensitivity`]).
    pub ca_hindsight_excluded: Option<u64>,
    /// Later splits undone on the session's bars.
    pub splits_undone: usize,
}

/// The run's own evidence for decision 7: which basis the bars were on.
#[derive(Debug, Clone, Serialize)]
pub struct Splits {
    pub checks: Vec<SplitRow>,
    pub todays_basis: usize,
    pub unadjusted: usize,
    pub ambiguous: usize,
    /// `Some(true)`: every check read today's basis, so undoing later
    /// splits was right; `Some(false)`: every one read unadjusted, so it was
    /// wrong; `None`: no checks, or mixed.
    pub undo_right: Option<bool>,
    pub conclusion: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SplitRow {
    pub symbol: String,
    pub ex_date: NaiveDate,
    /// `close_on / close_before`.
    pub ratio: Option<Decimal>,
    /// `old_rate / new_rate`: what an unadjusted feed shows.
    pub unadjusted_ratio: Option<Decimal>,
    pub basis: Basis,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// The ratio is nearer 1 than the split's.
    Today,
    /// Nearer the split's.
    Unadjusted,
    Ambiguous,
}

/// One session's posted five, both funnels.
#[derive(Debug, Clone, Serialize)]
pub struct Top5 {
    pub session: NaiveDate,
    pub movers: Vec<Pick>,
    pub movers_error: Option<String>,
    pub swing: Vec<Pick>,
    pub swing_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Pick {
    pub symbol: String,
    pub hint: Option<String>,
    pub setup: Option<String>,
    pub rank_score: Decimal,
}

// ---------- the criteria ----------

/// The dry run's log (any text; the data lines are found by their prefix)
/// and the stored ideas (the `GET /ideas` body, or the census scenario's log
/// holding it), judged.
pub fn run_compare(log: &str, ideas: &str) -> Result<Report, CompareError> {
    let all = lines::parse_log(log)?;
    if all.is_empty() {
        return Err(CompareError::NoLines);
    }
    let run = Run::index(all)?;
    let stored = Stored::new(read_ideas(ideas)?);
    Ok(judge(&run, &stored))
}

fn judge(run: &Run, stored: &Stored) -> Report {
    let population = population(stored);
    let g0 = g0(run, stored);
    let g1 = g1(run);
    let g2 = g2(run, stored);
    let g3 = g3(run, stored);
    let listed_ahead = listed_ahead(run, stored, &g1);
    let g4 = g4(run, stored);
    let verdict = Verdict {
        population_matches: population.matches,
        g0: g0.pass,
        g1: g1.pass,
        g2: g2.pass,
        g3: g3.pass,
        go_live_allowed: population.matches && g0.pass && g1.pass && g2.pass && g3.pass,
    };
    Report {
        verdict,
        population,
        run: run.run.clone(),
        g0,
        g1,
        g2,
        g3,
        listed_ahead,
        g4,
        ops: ops(run),
        splits: splits(run),
        top5: top5(run),
    }
}

fn population(stored: &Stored) -> Population {
    let rows: Vec<&Idea> = stored.census_rows().collect();
    let sessions: BTreeSet<NaiveDate> = rows.iter().filter_map(|i| i.raw.scan_date).collect();
    let pairs: BTreeSet<(NaiveDate, &str)> = rows
        .iter()
        .filter_map(|i| Some((i.raw.scan_date?, i.symbol.as_str())))
        .collect();
    let unclassified: Vec<String> = rows
        .iter()
        .filter(|i| i.thesis().is_none())
        .map(|i| i.label())
        .collect();
    let census_days: BTreeSet<NaiveDate> =
        weekdays(CENSUS_FIRST, CENSUS_LAST).into_iter().collect();
    Population {
        sessions: sessions.len(),
        rows: rows.len(),
        pairs: pairs.len(),
        theses: rows.len() - unclassified.len(),
        unclassified,
        matches: sessions == census_days
            && sessions.len() == CENSUS_SESSIONS
            && rows.len() == CENSUS_ROWS
            && pairs.len() == CENSUS_PAIRS,
    }
}

/// The stored rows of one session split into posts, oldest first.
fn posts(rows: &[&Idea]) -> Vec<Vec<usize>> {
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by_key(|&n| rows[n].raw.created_at);
    let gap = Duration::seconds(POST_GAP_SECS);
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut last: Option<DateTime<Utc>> = None;
    for n in order {
        let at = rows[n].raw.created_at;
        let joins = last.is_some_and(|prev| at - prev <= gap);
        if let Some(post) = out.last_mut().filter(|_| joins) {
            post.push(n);
        } else {
            out.push(vec![n]);
        }
        last = Some(at);
    }
    out
}

fn g0(run: &Run, stored: &Stored) -> G0 {
    let census: BTreeSet<NaiveDate> = weekdays(CENSUS_FIRST, CENSUS_LAST).into_iter().collect();
    let mut days: BTreeSet<NaiveDate> = census.clone();
    days.extend(
        run.scans
            .keys()
            .filter(|(_, f)| f == funnel::MOVERS_V1)
            .map(|(s, _)| *s),
    );
    days.extend(
        stored
            .ideas
            .iter()
            .filter(|i| i.is_scan() && i.funnel == funnel::MOVERS_V1)
            .filter_map(|i| i.raw.scan_date),
    );
    let mut movers = MoversAgreement::default();
    let sessions: Vec<G0Session> = days
        .into_iter()
        .map(|s| g0_session(run, stored, s, census.contains(&s), &mut movers))
        .collect();
    let reproduced = sessions
        .iter()
        .filter(|s| s.gated && s.outcome.reproduced())
        .count();
    G0 {
        pass: reproduced >= G0_MIN_REPRODUCED,
        reproduced,
        sessions,
        movers,
    }
}

fn g0_session(
    run: &Run,
    stored: &Stored,
    session: NaiveDate,
    gated: bool,
    agreement: &mut MoversAgreement,
) -> G0Session {
    let rows = stored.session_rows(session, funnel::MOVERS_V1);
    let scheduled = ny(next_weekday(session), SCHEDULED_POST_ET);
    let tolerance = Duration::minutes(POST_TOLERANCE_MINUTES);
    let is_scheduled =
        |i: &Idea| scheduled.is_some_and(|at| (i.raw.created_at - at).abs() <= tolerance);
    let mut posted: Vec<&Idea> = rows.iter().copied().filter(|i| is_scheduled(i)).collect();
    posted.sort_by(|a, b| {
        b.raw
            .rank_score
            .cmp(&a.raw.rank_score)
            .then_with(|| a.raw.created_at.cmp(&b.raw.created_at))
    });
    let rescan_rows: Vec<&Idea> = rows.iter().copied().filter(|i| !is_scheduled(i)).collect();
    let rescans = posts(&rescan_rows)
        .into_iter()
        .map(|post| Post {
            at: rescan_rows[post[0]].raw.created_at,
            symbols: post
                .iter()
                .map(|&n| rescan_rows[n].symbol.clone())
                .collect(),
        })
        .collect();
    let post_at = posted.iter().map(|i| i.raw.created_at).min();
    let stored_syms: Vec<String> = posted.iter().map(|i| i.symbol.clone()).collect();

    let scan = run.scan(session, funnel::MOVERS_V1);
    let mut out = G0Session {
        session,
        gated,
        post_at,
        stored: stored_syms.clone(),
        replay_top: Vec::new(),
        replay_walk: Vec::new(),
        outcome: G0Outcome::NoReplay,
        named: Vec::new(),
        causes: Vec::new(),
        fact_mismatches: Vec::new(),
        rescans,
        splits_undone: Vec::new(),
        replay_error: None,
    };

    // The stored is_top_mover against the reconstructed list, every stored
    // row of the session (re-scans counted apart: theirs was a later
    // morning's live list).
    let movers_set: Option<BTreeSet<&str>> = scan
        .and_then(|s| s.line.movers.as_ref())
        .map(|m| m.symbols.iter().map(|s| bare(s)).collect());
    let mut flag_mismatch: BTreeSet<String> = BTreeSet::new();
    if let Some(set) = &movers_set {
        for row in &rows {
            let Some(flag) = row.facts.is_top_mover else {
                continue;
            };
            let agree = flag == set.contains(row.symbol.as_str());
            if is_scheduled(row) {
                agreement.scheduled_total += 1;
                agreement.scheduled_agree += usize::from(agree);
            } else {
                agreement.rescan_total += 1;
                agreement.rescan_agree += usize::from(agree);
            }
            if !agree {
                let when = if is_scheduled(row) { "" } else { " (re-scan)" };
                agreement.mismatches.push(format!(
                    "{}: stored {flag}, rebuilt {}{when}",
                    row.label(),
                    !flag
                ));
                if is_scheduled(row) {
                    flag_mismatch.insert(row.symbol.clone());
                }
            }
        }
    }

    let Some(scan) = scan else {
        out.replay_error = Some("no movers_v1 line".into());
        if posted.is_empty() && !gated {
            out.outcome = G0Outcome::NoStoredSet;
        }
        return out;
    };
    if let Some(e) = scan.error_text() {
        out.replay_error = Some(e);
        return out;
    }
    let walk: Vec<String> = scan
        .cands
        .iter()
        .flatten()
        .map(|c| c.symbol.clone())
        .collect();
    let top: Vec<String> = walk.iter().take(scan.line.top_n).cloned().collect();
    out.replay_walk = walk.clone();
    out.replay_top = top.clone();
    out.splits_undone = scan
        .line
        .splits_undone
        .iter()
        .filter(|u| {
            let sym = bare(&u.symbol);
            stored_syms.iter().any(|s| s == sym) || walk.iter().any(|w| w == sym)
        })
        .map(|u| format!("{} {} x{}", u.symbol, u.ex_date, show(u.factor.round_dp(6))))
        .collect();
    if posted.is_empty() {
        out.outcome = if gated {
            out.causes.push("no scheduled post stored".into());
            G0Outcome::Miss
        } else {
            G0Outcome::NoStoredSet
        };
        return out;
    }

    // Facts of every stored symbol the replay also ranked.
    for p in &posted {
        if let Some(c) = scan.cand(&p.symbol) {
            out.fact_mismatches
                .extend(fact_mismatches(&p.symbol, &p.facts, &c.movers));
        }
    }

    let stored_set: BTreeSet<&str> = stored_syms.iter().map(String::as_str).collect();
    let top_set: BTreeSet<&str> = top.iter().map(String::as_str).collect();
    let positions: Vec<Option<usize>> = stored_syms.iter().map(|s| scan.position(s)).collect();
    let all_in = positions.iter().all(Option::is_some);
    let found: Vec<usize> = positions.iter().flatten().copied().collect();
    let in_order = found.windows(2).all(|w| w[0] < w[1]);

    // The symbols walked ahead of the last stored one found, that the post
    // did not carry, each named.
    let cut = found
        .iter()
        .max()
        .map_or(scan.line.top_n.min(walk.len()), |k| k + 1);
    let post = post_at.or(scheduled).unwrap_or(DateTime::<Utc>::MIN_UTC);
    out.named = walk[..cut]
        .iter()
        .filter(|w| !stored_set.contains(w.as_str()))
        .map(|w| Named {
            symbol: w.clone(),
            reason: stored.unseen_drop(w, post),
        })
        .collect();

    let exact = top_set == stored_set;
    out.outcome = if exact {
        out.named.clear();
        G0Outcome::Exact
    } else if all_in && in_order {
        G0Outcome::Aligned
    } else {
        G0Outcome::Miss
    };
    if out.outcome == G0Outcome::Miss {
        for (sym, pos) in stored_syms.iter().zip(&positions) {
            if pos.is_none() {
                out.causes
                    .push(format!("{sym}: {}", absent_cause(scan, sym)));
            }
            if flag_mismatch.contains(sym) {
                out.causes.push(format!("{sym}: is_top_mover mismatch"));
            }
        }
        if !in_order {
            let mut replay_order: Vec<(usize, &str)> = stored_syms
                .iter()
                .zip(&positions)
                .filter_map(|(s, p)| Some(((*p)?, s.as_str())))
                .collect();
            replay_order.sort();
            out.causes.push(format!(
                "out of order: stored {}, replay {}",
                stored_syms.join(" > "),
                replay_order
                    .iter()
                    .map(|(_, s)| *s)
                    .collect::<Vec<_>>()
                    .join(" > ")
            ));
        }
    }
    out
}

/// Why a stored symbol is not in the replay's walk, from the line's explain
/// and its post-shortlist drops.
fn absent_cause(scan: &Scan, symbol: &str) -> String {
    if let Some(e) = scan.line.explain.get(symbol) {
        return match e.fate {
            Fate::Dropped => format!("dropped ({})", reasons_text(&e.reasons)),
            Fate::NotReached => format!("ranked below {}", scan.line.walk_top_n),
            Fate::NotInSession => "not in the session's grouped bars".into(),
            Fate::Candidate => format!(
                "explained as candidate {} but not in the request",
                e.rank.map_or("?".into(), |r| r.to_string())
            ),
        };
    }
    let reasons = later_drops(scan, symbol);
    if reasons.is_empty() {
        "not in the walk (no --explain pair for it)".into()
    } else {
        format!("dropped ({})", reasons_text(&reasons))
    }
}

fn later_drops(scan: &Scan, symbol: &str) -> Vec<String> {
    scan.line
        .post_shortlist_drops
        .iter()
        .filter(|(s, _)| bare(s) == symbol)
        .map(|(_, r)| r.clone())
        .collect()
}

/// The hint on a price, move or volume that differs from the stored one.
const SPLIT_OR_REVISION: &str = "split or vendor revision";

/// The six stored facts against the replay's, each to [`FACT_DP`] places.
fn fact_mismatches(symbol: &str, stored: &MoversFacts, replay: &MoversFacts) -> Vec<FactMismatch> {
    let eq = |a: Option<Decimal>, b: Option<Decimal>| {
        a.map(|x| x.round_dp(FACT_DP)) == b.map(|x| x.round_dp(FACT_DP))
    };
    let mut out = Vec::new();
    let mut dec_field = |field, hint, a: Option<Decimal>, b: Option<Decimal>| {
        if !eq(a, b) {
            out.push(FactMismatch {
                symbol: symbol.to_string(),
                field,
                stored: show_opt(a),
                replay: show_opt(b),
                hint,
            });
        }
    };
    // A split the replay undid, one the live scan read unadjusted, or the
    // vendor's later revision of the session's volume: the session line's
    // `splits_undone` tells the first apart, not this hint.
    dec_field("price", SPLIT_OR_REVISION, stored.price, replay.price);
    dec_field(
        "change_pct",
        SPLIT_OR_REVISION,
        stored.change_pct,
        replay.change_pct,
    );
    dec_field("volume", SPLIT_OR_REVISION, stored.volume, replay.volume);
    dec_field(
        "composite",
        "bars window",
        stored.composite,
        replay.composite,
    );
    dec_field(
        "signals.atr_14_pct",
        "bars window",
        stored.atr_pct(),
        replay.atr_pct(),
    );
    if stored.is_top_mover != replay.is_top_mover {
        let b = |v: Option<bool>| v.map_or("null".to_string(), |v| v.to_string());
        out.push(FactMismatch {
            symbol: symbol.to_string(),
            field: "is_top_mover",
            stored: b(stored.is_top_mover),
            replay: b(replay.is_top_mover),
            hint: "movers",
        });
    }
    out
}

fn g1(run: &Run) -> G1 {
    let mut out = G1 {
        pass: false,
        sessions: 0,
        sessions_failed: Vec::new(),
        candidates: 0,
        short_hints: 0,
        ca_checked: 0,
        violations: Vec::new(),
        rr_flags: Vec::new(),
        twice: twice_check(run.run.as_ref()),
    };
    for ((session, f), scan) in &run.scans {
        if f != funnel::SWING_V1 {
            continue;
        }
        out.sessions += 1;
        let Some(cands) = &scan.cands else {
            out.sessions_failed.push(format!(
                "{session}: {}",
                scan.error_text().unwrap_or_default()
            ));
            continue;
        };
        for c in cands {
            out.candidates += 1;
            out.short_hints += usize::from(c.hint.as_deref() == Some("short"));
            out.ca_checked += usize::from(
                c.swing
                    .exclusions_checked
                    .as_ref()
                    .is_some_and(|e| e.corporate_actions),
            );
            let (violations, flag) = g1_candidate(*session, c);
            out.violations.extend(violations);
            out.rr_flags.extend(flag);
        }
    }
    out.pass = out.violations.is_empty() && out.sessions_failed.is_empty() && out.twice.pass;
    out
}

/// The recomputed reward to risk meets [`G1_MIN_RR`] up to the rounding:
/// it fails only when even the largest the rounded values allow,
/// `(reward + 1e-6) / (risk - 1e-6)`, is under the floor. A risk within the
/// rounding of zero fails.
fn rr_holds(reward: Decimal, risk: Decimal) -> bool {
    risk > G1_DIFF_ROUNDING
        && (reward + G1_DIFF_ROUNDING)
            .checked_div(risk - G1_DIFF_ROUNDING)
            .is_some_and(|rr| rr >= G1_MIN_RR)
}

/// The level is within [`G1_MAX_LEVEL_DIST`] of the price up to the
/// rounding: it fails only when `(|level - price| - 1e-6) / price` is over
/// it. `price` is positive.
fn level_holds(level: Decimal, price: Decimal) -> bool {
    ((level - price).abs() - G1_DIFF_ROUNDING)
        .checked_div(price)
        .is_some_and(|dist| dist <= G1_MAX_LEVEL_DIST)
}

/// The stop is at least [`G1_MIN_STOP_ATR`] ATRs away up to the rounding:
/// it fails only when `risk + 1.5e-6 < 0.5 x atr14`.
fn stop_holds(risk: Decimal, atr14: Decimal) -> bool {
    risk + G1_STOP_ROUNDING >= G1_MIN_STOP_ATR * atr14
}

/// How far a stated `geometry_rr` may be from the recomputed `rr` before it
/// is flagged: the recomputed one moves by up to `(1e-6 + rr x 1e-6) /
/// risk` from the rounding of its inputs, and the stated one by
/// [`G1_STATED_ROUNDING`] from its own.
pub fn rr_flag_bound(rr: Decimal, risk: Decimal) -> Decimal {
    (G1_DIFF_ROUNDING + rr * G1_DIFF_ROUNDING)
        .checked_div(risk)
        .unwrap_or(Decimal::MAX)
        .saturating_add(G1_STATED_ROUNDING)
}

/// One swing candidate's G1 checks, every number recomputed from its
/// `rank_facts` geometry and judged up to the 6-dp rounding of the values
/// it is recomputed from ([`G1_DIFF_ROUNDING`]); and the stated reward to
/// risk, flagged where it differs from the recomputed by more than that
/// rounding allows ([`rr_flag_bound`]).
fn g1_candidate(session: NaiveDate, c: &Cand) -> (Vec<Violation>, Option<RrFlag>) {
    let mut v = Vec::new();
    let mut fail = |check: &'static str, detail: String| {
        v.push(Violation {
            session,
            symbol: c.symbol.clone(),
            check,
            detail,
        })
    };
    let f = &c.swing;
    let Some(price) = f.price.filter(|p| *p > Decimal::ZERO) else {
        fail(check::UNREADABLE, "no positive price".into());
        return (v, None);
    };
    if price < G1_MIN_PRICE {
        fail(
            check::PRICE_BELOW_FLOOR,
            format!("price {} < {}", show(price), show(G1_MIN_PRICE)),
        );
    }
    if c.hint.as_deref() == Some("short") && f.shortable != Some(true) {
        fail(
            check::SHORT_NOT_SHORTABLE,
            format!("short hint, shortable {:?}", f.shortable),
        );
    }
    let mut flag = None;
    let setup = f.setup.as_ref().filter(|s| s.name.is_some());
    match setup.map(|s| (s, s.level, s.invalidation, s.target_ref)) {
        None => fail(check::NO_SETUP, "no setup".into()),
        Some((_, None, _, _) | (_, _, None, _) | (_, _, _, None)) => fail(
            check::UNREADABLE,
            "setup without level, invalidation or target_ref".into(),
        ),
        Some((s, Some(level), Some(inv), Some(target))) => {
            let risk = (price - inv).abs();
            let reward = (target - price).abs();
            match reward.checked_div(risk).filter(|_| risk > G1_DIFF_ROUNDING) {
                None => fail(
                    check::RR_BELOW_FLOOR,
                    format!(
                        "invalidation within {} of the price",
                        show(G1_DIFF_ROUNDING)
                    ),
                ),
                Some(rr) => {
                    if !rr_holds(reward, risk) {
                        fail(
                            check::RR_BELOW_FLOOR,
                            format!(
                                "recomputed rr {} < {} (stated {})",
                                show(rr.round_dp(6)),
                                show(G1_MIN_RR),
                                show_opt(s.geometry_rr)
                            ),
                        );
                    }
                    if let Some(stated) = s.geometry_rr {
                        if (stated - rr).abs() > rr_flag_bound(rr, risk) {
                            flag = Some(RrFlag {
                                session,
                                symbol: c.symbol.clone(),
                                stated,
                                recomputed: rr.round_dp(9),
                            });
                        }
                    }
                }
            }
            if !level_holds(level, price) {
                let dist = (level - price).abs() / price;
                fail(
                    check::LEVEL_TOO_FAR,
                    format!(
                        "level {} is {} from {}",
                        show(level),
                        pct(dist),
                        show(price)
                    ),
                );
            }
            match f.structure.as_ref().and_then(|s| s.atr14) {
                None => fail(check::UNREADABLE, "no structure.atr14".into()),
                Some(atr) if !stop_holds(risk, atr) => fail(
                    check::STOP_TOO_TIGHT,
                    format!("stop {} away, ATR {}", show(risk), show(atr)),
                ),
                Some(_) => {}
            }
        }
    }
    let checked = f
        .exclusions_checked
        .as_ref()
        .is_some_and(|e| e.corporate_actions);
    if checked {
        match &f.corporate_actions {
            None => fail(
                check::CORPORATE_ACTION_IN_WINDOW,
                "checked, but no corporate_actions listed".into(),
            ),
            Some(actions) => {
                let from = session - Duration::days(G1_CA_LOOKBACK_DAYS);
                let to = session + Duration::days(G1_CA_LOOKAHEAD_DAYS);
                for a in actions {
                    let reorganization = MERGER_KINDS.contains(&a.kind.as_str())
                        && a.acquirer
                            .as_deref()
                            .is_some_and(|acq| a.symbols.iter().any(|s| s == acq));
                    if (from..=to).contains(&a.date) && !reorganization {
                        fail(
                            check::CORPORATE_ACTION_IN_WINDOW,
                            format!("{} dated {}", a.kind, a.date),
                        );
                    }
                }
            }
        }
    }
    (v, flag)
}

fn twice_check(run: Option<&RunLine>) -> TwiceCheck {
    let Some(r) = run else {
        return TwiceCheck {
            pass: false,
            detail: "no run line".into(),
        };
    };
    let t = &r.twice;
    let (pass, detail) = if !t.checked {
        (false, "--twice was not run".to_string())
    } else if !t.identical || !t.differing.is_empty() {
        let pairs: Vec<String> = t
            .differing
            .iter()
            .map(|(s, f)| format!("{s} {f}"))
            .collect();
        (false, format!("pass 2 differed: {}", pairs.join(", ")))
    } else if t.pass2_vendor_calls > 0 {
        // A replay view never reaches a vendor: the field counts the reads
        // pass 2 asked that pass 1's transcript did not hold.
        (
            false,
            format!(
                "pass 2 asked {} reads pass 1 did not make",
                t.pass2_vendor_calls
            ),
        )
    } else {
        (
            true,
            "identical, no pass-2 read outside pass 1's".to_string(),
        )
    };
    TwiceCheck { pass, detail }
}

/// A funnel's fate for `symbol` at a session, in words.
fn fate_text(scan: Option<&Scan>, symbol: &str) -> String {
    let Some(scan) = scan else {
        return "no line".into();
    };
    if let Some(e) = scan.error_text() {
        return e;
    }
    if let (Some(n), Some(c)) = (scan.position(symbol), scan.cand(symbol)) {
        let mut s = format!("candidate #{}", n + 1);
        if n >= scan.line.top_n {
            let _ = write!(s, " (past the {} posted)", scan.line.top_n);
        }
        if let Some(setup) = c.swing.setup.as_ref().and_then(|s| s.name.as_deref()) {
            let _ = write!(s, " {setup}");
        }
        if let Some(h) = &c.hint {
            let _ = write!(s, " {h}");
        }
        return s;
    }
    match scan.line.explain.get(symbol) {
        Some(e) => match e.fate {
            Fate::Dropped => format!("dropped: {}", e.reasons.join(", ")),
            Fate::NotReached => "not reached".into(),
            Fate::NotInSession => "not in session".into(),
            Fate::Candidate => "candidate (not in the request)".into(),
        },
        None => {
            let reasons = later_drops(scan, symbol);
            if reasons.is_empty() {
                "not posted (not explained)".into()
            } else {
                format!("dropped: {}", reasons.join(", "))
            }
        }
    }
}

fn g2(run: &Run, stored: &Stored) -> G2 {
    let rows: Vec<&Idea> = stored.census_rows().collect();
    let categories: Vec<G2Category> = Category::ALL
        .into_iter()
        .map(|cat| {
            let judged = |matches: &dyn Fn(&str) -> bool| {
                let members: Vec<&Idea> = rows
                    .iter()
                    .copied()
                    .filter(|i| i.thesis().is_some_and(matches))
                    .collect();
                recall(run, cat, &members)
            };
            let list_a = judged(&|t| cat.in_list_a(t));
            let list_b = judged(&|t| cat.in_list_b(t));
            let pass = list_a.recall.is_some_and(|r| r >= cat.min_recall());
            G2Category {
                category: cat,
                min_recall: cat.min_recall(),
                list_a,
                list_b,
                pass,
            }
        })
        .collect();
    let mut named = Vec::new();
    for sym in NAMED_CASES {
        for session in run.sessions() {
            let m = run.scan(session, funnel::MOVERS_V1);
            let s = run.scan(session, funnel::SWING_V1);
            let mentions = |scan: Option<&Scan>| {
                scan.is_some_and(|sc| {
                    sc.position(sym).is_some()
                        || sc
                            .line
                            .explain
                            .get(*sym)
                            .is_some_and(|e| e.fate != Fate::NotInSession)
                        || !later_drops(sc, sym).is_empty()
                })
            };
            if mentions(m) || mentions(s) {
                named.push(NamedCase {
                    symbol: sym.to_string(),
                    session,
                    movers: fate_text(m, sym),
                    swing: fate_text(s, sym),
                });
            }
        }
    }
    G2 {
        pass: categories.iter().all(|c| c.pass),
        categories,
        named,
    }
}

/// One category's recall over its member rows: a row is handled when the
/// swing funnel does not post it at its session, or, for not shortable,
/// does not post it with a short hint. A session the swing funnel did not
/// run (or failed) handles nothing.
fn recall(run: &Run, cat: Category, members: &[&Idea]) -> Recall {
    let pairs: BTreeSet<(Option<NaiveDate>, &str)> = members
        .iter()
        .map(|i| (i.raw.scan_date, i.symbol.as_str()))
        .collect();
    let members: Vec<Member> = members
        .iter()
        .map(|i| {
            let scan = i.raw.scan_date.and_then(|s| run.scan(s, funnel::SWING_V1));
            let handled = match scan {
                Some(sc) if sc.cands.is_some() => {
                    let posted = sc.posted().iter().find(|c| c.symbol == i.symbol);
                    match cat {
                        Category::NotShortable => {
                            !posted.is_some_and(|c| c.hint.as_deref() == Some("short"))
                        }
                        _ => posted.is_none(),
                    }
                }
                _ => false,
            };
            Member {
                row: i.label(),
                handled,
                swing: fate_text(scan, &i.symbol),
            }
        })
        .collect();
    let handled = members.iter().filter(|m| m.handled).count();
    Recall {
        rows: members.len(),
        pairs: pairs.len(),
        handled,
        recall: ratio(handled, members.len()),
        members,
    }
}

fn g3(run: &Run, stored: &Stored) -> G3 {
    g3_without(run, stored, &BTreeSet::new())
}

/// The swing candidates a scan of `session` posted, but those in `removed`
/// (by session and symbol).
fn kept<'a>(
    scan: &'a Scan,
    session: NaiveDate,
    removed: &BTreeSet<(NaiveDate, String)>,
) -> Vec<&'a Cand> {
    scan.posted()
        .iter()
        .filter(|c| !removed.contains(&(session, c.symbol.clone())))
        .collect()
}

/// G3 and yield over the census sessions' swing candidates but those in
/// `removed`: none for the gated result, the listed-ahead ones for its
/// sensitivity ([`ListedAheadSensitivity`]).
fn g3_without(run: &Run, stored: &Stored, removed: &BTreeSet<(NaiveDate, String)>) -> G3 {
    let census: BTreeSet<NaiveDate> = weekdays(CENSUS_FIRST, CENSUS_LAST).into_iter().collect();
    let census_symbols: BTreeSet<&str> = stored.census_rows().map(|i| i.symbol.as_str()).collect();
    let mut days = census.clone();
    days.extend(
        run.scans
            .keys()
            .filter(|(_, f)| f == funnel::SWING_V1)
            .map(|(s, _)| *s),
    );
    let per_session: Vec<YieldRow> = days
        .iter()
        .map(|s| {
            let scan = run.scan(*s, funnel::SWING_V1);
            YieldRow {
                session: *s,
                gated: census.contains(s),
                candidates: scan.map_or(0, |sc| kept(sc, *s, removed).len()),
                error: match scan {
                    None => Some("no swing_v1 line".into()),
                    Some(sc) => sc.error_text(),
                },
            }
        })
        .collect();
    let cands: Vec<&Cand> = census
        .iter()
        .filter_map(|s| Some((*s, run.scan(*s, funnel::SWING_V1)?)))
        .flat_map(|(s, sc)| kept(sc, s, removed))
        .collect();
    let n = cands.len();

    let abs_moves: Vec<Decimal> = cands
        .iter()
        .filter_map(|c| c.swing.change_pct.map(|x| x.abs()))
        .collect();
    let prices: Vec<Decimal> = cands.iter().filter_map(|c| c.swing.price).collect();
    let med_move = (abs_moves.len() == n).then(|| median(abs_moves)).flatten();
    let med_price = (prices.len() == n).then(|| median(prices)).flatten();
    let thin: Vec<String> = cands
        .iter()
        .filter(|c| {
            c.swing
                .dollar_volume
                .is_none_or(|d| d < G3_MIN_DOLLAR_VOLUME)
        })
        .map(|c| c.symbol.clone())
        .collect();
    let overlap = cands
        .iter()
        .filter(|c| census_symbols.contains(c.symbol.as_str()))
        .count();
    let distinct: BTreeSet<&str> = cands.iter().map(|c| c.symbol.as_str()).collect();
    let overlap_share = ratio(overlap, n);
    let distinct_share = ratio(distinct.len(), n);

    let metrics = vec![
        Metric {
            name: "median |change_pct|",
            value: show_opt(med_move),
            needs: format!("<= {}", show(G3_MAX_MEDIAN_ABS_CHANGE_PCT)),
            pass: med_move.is_some_and(|m| m <= G3_MAX_MEDIAN_ABS_CHANGE_PCT),
        },
        Metric {
            name: "median price",
            value: show_opt(med_price),
            needs: format!(">= {}", show(G3_MIN_MEDIAN_PRICE)),
            pass: med_price.is_some_and(|m| m >= G3_MIN_MEDIAN_PRICE),
        },
        Metric {
            name: "every dollar_volume",
            value: if thin.is_empty() {
                format!("all {n}")
            } else {
                format!("below: {}", thin.join(" "))
            },
            needs: format!(">= {}", show(G3_MIN_DOLLAR_VOLUME)),
            pass: thin.is_empty(),
        },
        Metric {
            name: "share in the census rows' symbols",
            value: overlap_share.map_or("n/a".into(), |s| format!("{overlap} of {n} ({})", pct(s))),
            needs: format!("<= {}", pct(G3_MAX_OVERLAP_SHARE)),
            pass: overlap_share.is_some_and(|s| s <= G3_MAX_OVERLAP_SHARE),
        },
        Metric {
            name: "distinct symbols / candidates",
            value: distinct_share.map_or("n/a".into(), |s| {
                format!("{} of {n} ({})", distinct.len(), pct(s))
            }),
            needs: format!(">= {}", pct(G3_MIN_DISTINCT_SHARE)),
            pass: distinct_share.is_some_and(|s| s >= G3_MIN_DISTINCT_SHARE),
        },
    ];
    let metrics_pass = metrics.iter().filter(|m| m.pass).count() >= G3_MIN_METRICS;

    let gated: Vec<usize> = per_session
        .iter()
        .filter(|r| r.gated)
        .map(|r| r.candidates)
        .collect();
    let at_least = |k: usize| gated.iter().filter(|&&c| c >= k).count();
    let yield_checks = vec![
        Metric {
            name: "sessions with >= 3",
            value: format!("{} of {}", at_least(YIELD_SOME), gated.len()),
            needs: format!(">= {YIELD_SOME_SESSIONS}"),
            pass: at_least(YIELD_SOME) >= YIELD_SOME_SESSIONS,
        },
        Metric {
            name: "sessions with >= 1",
            value: format!("{} of {}", at_least(YIELD_ANY), gated.len()),
            needs: format!("all {CENSUS_SESSIONS}"),
            pass: at_least(YIELD_ANY) == gated.len() && gated.len() == CENSUS_SESSIONS,
        },
        Metric {
            name: "sessions with 5",
            value: format!("{} of {}", at_least(YIELD_FULL), gated.len()),
            needs: format!(">= {YIELD_FULL_SESSIONS}"),
            pass: at_least(YIELD_FULL) >= YIELD_FULL_SESSIONS,
        },
    ];
    let yield_pass = yield_checks.iter().all(|m| m.pass);
    G3 {
        pass: metrics_pass && yield_pass,
        metrics_pass,
        yield_pass,
        candidates: n,
        metrics,
        yield_checks,
        per_session,
    }
}

fn listed_ahead(run: &Run, stored: &Stored, g1: &G1) -> ListedAheadSensitivity {
    let mut actions = Vec::new();
    let mut removed: BTreeSet<(NaiveDate, String)> = BTreeSet::new();
    for ((session, f), scan) in &run.scans {
        if f != funnel::SWING_V1 {
            continue;
        }
        for a in scan.line.ca_listed_ahead.iter().flatten() {
            let symbol = bare(&a.symbol).to_string();
            removed.insert((*session, symbol.clone()));
            actions.push(AheadAction {
                session: *session,
                symbol,
                kind: a.kind.clone(),
                date: a.date,
                process_date: a.process_date,
            });
        }
    }
    let ca: Vec<&Violation> = g1
        .violations
        .iter()
        .filter(|v| v.check == check::CORPORATE_ACTION_IN_WINDOW)
        .collect();
    ListedAheadSensitivity {
        g1_ca_violations: ca.len(),
        g1_ca_violations_removed: ca
            .iter()
            .filter(|v| !removed.contains(&(v.session, v.symbol.clone())))
            .count(),
        g3_removed: g3_without(run, stored, &removed),
        candidates: removed.into_iter().collect(),
        actions,
    }
}

fn g4(run: &Run, stored: &Stored) -> G4 {
    // Swing: every candidate, on its setup's side.
    let mut by_group: BTreeMap<String, Vec<Outcome>> = BTreeMap::new();
    let mut all: BTreeMap<Side, Vec<Outcome>> = BTreeMap::new();
    for ((session, f), scan) in &run.scans {
        if f != funnel::SWING_V1 {
            continue;
        }
        for c in scan.posted() {
            let setup = c.swing.setup.as_ref();
            let Some(side) = setup
                .and_then(|s| s.direction.as_deref())
                .and_then(Side::parse)
            else {
                continue;
            };
            let name = setup.and_then(|s| s.name.clone()).unwrap_or_default();
            let atr_pct = c.swing.structure.as_ref().and_then(|s| s.atr_pct);
            let o = run
                .forward(*session, &c.symbol)
                .map_or(Outcome::NoData, |f| first_touch(f, atr_pct, side));
            by_group
                .entry(format!("{name} {}", side.as_str()))
                .or_default()
                .push(o);
            all.entry(side).or_default().push(o);
        }
    }
    let mut swing: Vec<G4Row> = by_group.iter().map(|(g, o)| G4Row::new(g, o)).collect();
    swing.extend(
        all.iter()
            .map(|(side, o)| G4Row::new(format!("all {}", side.as_str()), o)),
    );

    let both_ways = |entries: Vec<(NaiveDate, String, Option<Decimal>)>| -> Vec<G4Row> {
        [Side::Long, Side::Short]
            .into_iter()
            .map(|side| {
                let outcomes: Vec<Outcome> = entries
                    .iter()
                    .map(|(s, sym, atr)| {
                        run.forward(*s, sym)
                            .map_or(Outcome::NoData, |f| first_touch(f, *atr, side))
                    })
                    .collect();
                G4Row::new(side.as_str(), &outcomes)
            })
            .collect()
    };
    let movers_entries = run
        .scans
        .iter()
        .filter(|((_, f), _)| f == funnel::MOVERS_V1)
        .flat_map(|((s, _), scan)| {
            scan.posted()
                .iter()
                .map(|c| (*s, c.symbol.clone(), c.movers.atr_pct()))
        })
        .collect();
    let stored_entries = stored
        .census_rows()
        .filter_map(|i| Some((i.raw.scan_date?, i.symbol.clone(), i.facts.atr_pct())))
        .collect();
    G4 {
        swing,
        movers: both_ways(movers_entries),
        stored: both_ways(stored_entries),
    }
}

fn ops(run: &Run) -> Ops {
    let rows: Vec<OpsRow> = run
        .scans
        .iter()
        .map(|((s, f), scan)| OpsRow {
            session: *s,
            funnel: f.clone(),
            calls: scan.line.calls,
            secs: scan.line.secs,
            within: scan.line.calls.total() <= OPS_MAX_CALLS && scan.line.secs <= OPS_MAX_SECS,
            ca_hindsight_excluded: scan.line.ca_hindsight_excluded,
            splits_undone: scan.line.splits_undone.len(),
        })
        .collect();
    Ops {
        over_budget: rows.iter().filter(|r| !r.within).count(),
        rows,
        peak_rss_kb: run.run.as_ref().and_then(|r| r.peak_rss_kb),
        secs_total: run.run.as_ref().map(|r| r.secs_total),
        calls_total: run.run.as_ref().map(|r| r.calls_total),
    }
}

/// How far apart two positive ratios are, as the larger over the smaller.
fn apart(a: Decimal, b: Decimal) -> Option<Decimal> {
    let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
    hi.checked_div(lo)
}

fn splits(run: &Run) -> Splits {
    let checks: Vec<SplitRow> = run
        .split_checks
        .iter()
        .map(|c| {
            let ratio = c
                .close_on
                .checked_div(c.close_before)
                .filter(|r| *r > Decimal::ZERO);
            let unadjusted = c
                .old_rate
                .checked_div(c.new_rate)
                .filter(|r| *r > Decimal::ZERO);
            let basis = match (ratio, unadjusted) {
                (Some(r), Some(u)) => match (apart(r, Decimal::ONE), apart(r, u)) {
                    (Some(to_one), Some(to_split)) if to_one < to_split => Basis::Today,
                    (Some(to_one), Some(to_split)) if to_split < to_one => Basis::Unadjusted,
                    _ => Basis::Ambiguous,
                },
                _ => Basis::Ambiguous,
            };
            SplitRow {
                symbol: c.symbol.clone(),
                ex_date: c.ex_date,
                ratio: ratio.map(|r| r.round_dp(6)),
                unadjusted_ratio: unadjusted.map(|u| u.round_dp(6)),
                basis,
            }
        })
        .collect();
    let count = |b: Basis| checks.iter().filter(|c| c.basis == b).count();
    let (today, unadj, amb) = (
        count(Basis::Today),
        count(Basis::Unadjusted),
        count(Basis::Ambiguous),
    );
    let (undo_right, conclusion) = if checks.is_empty() {
        (
            None,
            "no split_check lines: the run gives no evidence on the basis".to_string(),
        )
    } else if today > 0 && unadj == 0 {
        (
            Some(true),
            format!(
                "{today} of {} read today's basis: undoing later splits was right",
                checks.len()
            ),
        )
    } else if unadj > 0 && today == 0 {
        (
            Some(false),
            format!(
                "{unadj} of {} read unadjusted: undoing later splits was wrong",
                checks.len()
            ),
        )
    } else {
        (
            None,
            format!("mixed: {today} today's basis, {unadj} unadjusted, {amb} ambiguous"),
        )
    };
    Splits {
        checks,
        todays_basis: today,
        unadjusted: unadj,
        ambiguous: amb,
        undo_right,
        conclusion,
    }
}

fn top5(run: &Run) -> Vec<Top5> {
    let picks = |scan: Option<&Scan>| -> Vec<Pick> {
        scan.map_or(Vec::new(), |sc| {
            sc.posted()
                .iter()
                .map(|c| Pick {
                    symbol: c.symbol.clone(),
                    hint: c.hint.clone(),
                    setup: c.swing.setup.as_ref().and_then(|s| s.name.clone()),
                    rank_score: c.rank_score,
                })
                .collect()
        })
    };
    let error = |scan: Option<&Scan>, f: &str| match scan {
        None => Some(format!("no {f} line")),
        Some(sc) => sc.error_text(),
    };
    run.sessions()
        .into_iter()
        .map(|s| {
            let m = run.scan(s, funnel::MOVERS_V1);
            let w = run.scan(s, funnel::SWING_V1);
            Top5 {
                session: s,
                movers: picks(m),
                movers_error: error(m, funnel::MOVERS_V1),
                swing: picks(w),
                swing_error: error(w, funnel::SWING_V1),
            }
        })
        .collect()
}

// ---------- the record's tables ----------

fn pass_fail(p: bool) -> &'static str {
    if p {
        "PASS"
    } else {
        "FAIL"
    }
}

fn cell(s: &str) -> String {
    if s.is_empty() {
        "-".into()
    } else {
        s.replace('|', "\\|").replace('\n', " ")
    }
}

fn list(items: &[String]) -> String {
    items.join(" ")
}

fn kb(k: Option<u64>) -> String {
    k.map_or("n/a".into(), |k| format!("{k} kB"))
}

impl Report {
    /// The record's tables, in the criteria's order.
    pub fn markdown(&self) -> String {
        let mut o = String::new();
        self.md_verdict(&mut o);
        self.md_run(&mut o);
        self.md_g0(&mut o);
        self.md_g1(&mut o);
        self.md_g2(&mut o);
        self.md_g3(&mut o);
        self.md_listed_ahead(&mut o);
        self.md_g4(&mut o);
        self.md_ops(&mut o);
        self.md_splits(&mut o);
        self.md_top5(&mut o);
        o
    }

    fn md_verdict(&self, o: &mut String) {
        let v = &self.verdict;
        let p = &self.population;
        let _ = writeln!(o, "## Verdict\n");
        let _ = writeln!(o, "| Criterion | Result | Detail |\n|---|---|---|");
        let _ = writeln!(
            o,
            "| Population | {} | {} sessions, {} rows, {} pairs (pre-registered {CENSUS_SESSIONS}, {CENSUS_ROWS}, {CENSUS_PAIRS}) |",
            if v.population_matches { "as registered" } else { "DIFFERS" },
            p.sessions,
            p.rows,
            p.pairs
        );
        let _ = writeln!(
            o,
            "| G0 faithfulness | {} | {} of {CENSUS_SESSIONS} census sessions reproduced (needs >= {G0_MIN_REPRODUCED}) |",
            pass_fail(v.g0),
            self.g0.reproduced
        );
        let _ = writeln!(
            o,
            "| G1 structural | {} | {}{} violations over {} candidates in {} sessions; --twice: {} |",
            pass_fail(v.g1),
            self.g1
                .not_judged()
                .map_or(String::new(), |n| format!("{n}; ")),
            self.g1.violations.len(),
            self.g1.candidates,
            self.g1.sessions,
            self.g1.twice.detail
        );
        let g2: Vec<String> = self
            .g2
            .categories
            .iter()
            .map(|c| {
                format!(
                    "{} {} {}",
                    c.category.label(),
                    c.list_a.recall.map_or("n/a".into(), pct),
                    pass_fail(c.pass)
                )
            })
            .collect();
        let _ = writeln!(
            o,
            "| G2 exclusion recall | {} | {} |",
            pass_fail(v.g2),
            g2.join("; ")
        );
        let _ = writeln!(
            o,
            "| G3 pool | {} | {} of 5 metrics (needs >= {G3_MIN_METRICS}); yield {} |",
            pass_fail(v.g3),
            self.g3.metrics.iter().filter(|m| m.pass).count(),
            pass_fail(self.g3.yield_pass)
        );
        let la = &self.listed_ahead;
        let _ = writeln!(
            o,
            "| If Alpaca had listed them by the scan morning | reported | never gated: {} swing candidates named by {} actions listed ahead; removed, G1's corporate-action clause {} violations, G3 {}, yield {} |",
            la.candidates.len(),
            la.actions.len(),
            la.g1_ca_violations_removed,
            pass_fail(la.g3_removed.pass),
            pass_fail(la.g3_removed.yield_pass)
        );
        let _ = writeln!(o, "| G4 hindsight | reported | never gated |");
        let _ = writeln!(
            o,
            "\n**Go-live allowed: {}** (only when G0 to G3 pass on the pre-registered population).\n",
            if v.go_live_allowed { "yes" } else { "no" }
        );
    }

    fn md_run(&self, o: &mut String) {
        let _ = writeln!(o, "## The run\n");
        let Some(r) = &self.run else {
            let _ = writeln!(o, "No run line in the log.\n");
            return;
        };
        let _ = writeln!(
            o,
            "Sessions {} to {}: {} scanned in {:.1} s; peak RSS {}; vendor calls {} (Massive {}, Alpaca {}, Finnhub {}, Redis {}).",
            r.from,
            r.to,
            r.sessions,
            r.secs_total,
            kb(r.peak_rss_kb),
            r.calls_total.total(),
            r.calls_total.massive,
            r.calls_total.alpaca,
            r.calls_total.finnhub,
            r.calls_total.redis
        );
        let _ = writeln!(
            o,
            "Today's inputs, not each session's: asset list {}, universe facts {}, earnings calendar {}, {} assets listed.\n",
            r.today_inputs.asset_list,
            r.today_inputs.universe_facts,
            r.today_inputs
                .earnings_calendar
                .as_deref()
                .unwrap_or("not recorded"),
            r.today_inputs
                .asset_count
                .map_or("n/a".into(), |n| n.to_string())
        );
        let _ = writeln!(
            o,
            "Config:\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(&r.config).unwrap_or_default()
        );
    }

    fn md_g0(&self, o: &mut String) {
        let g = &self.g0;
        let _ = writeln!(
            o,
            "## G0, faithfulness: {} ({} of {CENSUS_SESSIONS} reproduced)\n",
            pass_fail(g.pass),
            g.reproduced
        );
        let _ = writeln!(
            o,
            "| Session | Stored set (post) | Replay top 5 | Replay walk | Verdict | Named differences | Fact mismatches | Re-scan posts |\n|---|---|---|---|---|---|---|---|"
        );
        for s in &g.sessions {
            let post = s.post_at.map_or(String::new(), |t| {
                format!(" ({})", t.format("%m-%d %H:%MZ"))
            });
            let mut verdict = s.outcome.as_str().to_string();
            if !s.gated {
                verdict.push_str(", not gated");
            }
            if let Some(e) = &s.replay_error {
                let _ = write!(verdict, ": {e}");
            }
            let mut named: Vec<String> = s
                .named
                .iter()
                .map(|n| format!("{} {}", n.symbol, n.reason))
                .collect();
            named.extend(s.causes.iter().cloned());
            let mut facts: Vec<String> = s
                .fact_mismatches
                .iter()
                .map(|m| {
                    format!(
                        "{} {}: {} vs {} ({})",
                        m.symbol, m.field, m.stored, m.replay, m.hint
                    )
                })
                .collect();
            if !s.splits_undone.is_empty() {
                facts.push(format!("splits undone: {}", s.splits_undone.join(", ")));
            }
            let rescans: Vec<String> = s
                .rescans
                .iter()
                .map(|p| format!("{}: {}", p.at.format("%m-%d %H:%MZ"), list(&p.symbols)))
                .collect();
            let _ = writeln!(
                o,
                "| {} | {}{} | {} | {} | {} | {} | {} | {} |",
                s.session,
                cell(&list(&s.stored)),
                post,
                cell(&list(&s.replay_top)),
                cell(&list(&s.replay_walk)),
                cell(&verdict),
                cell(&named.join("; ")),
                cell(&facts.join("; ")),
                cell(&rescans.join("; "))
            );
        }
        let m = &g.movers;
        let _ = writeln!(
            o,
            "\nReconstructed movers against the stored `is_top_mover`, every session with a movers line: {} of {} scheduled-post rows agree; {} of {} re-scan rows (posted later, on a later live list).",
            m.scheduled_agree, m.scheduled_total, m.rescan_agree, m.rescan_total
        );
        for x in &m.mismatches {
            let _ = writeln!(o, "- {x}");
        }
        let _ = writeln!(o);
    }

    fn md_g1(&self, o: &mut String) {
        let g = &self.g1;
        let _ = writeln!(
            o,
            "## G1, structural: {}{}\n",
            pass_fail(g.pass),
            g.not_judged().map_or(String::new(), |n| format!(" ({n})"))
        );
        let _ = writeln!(
            o,
            "Every limit is judged up to the 6-dp rounding of the recorded values: reward/risk fails only when (reward + {d}) / (risk - {d}) < {rr}, the level only when (|level - price| - {d}) / price > {lvl}, the stop only when risk + {stop} < {atr} x atr14.\n",
            d = show(G1_DIFF_ROUNDING),
            rr = show(G1_MIN_RR),
            lvl = show(G1_MAX_LEVEL_DIST),
            stop = show(G1_STOP_ROUNDING),
            atr = show(G1_MIN_STOP_ATR)
        );
        let _ = writeln!(
            o,
            "Checked: {} swing sessions ({} failed), {} candidates, {} short hints, {} with corporate actions checked. --twice: {}.\n",
            g.sessions,
            g.sessions_failed.len(),
            g.candidates,
            g.short_hints,
            g.ca_checked,
            g.twice.detail
        );
        for f in &g.sessions_failed {
            let _ = writeln!(o, "- failed session {f}");
        }
        if g.violations.is_empty() {
            let _ = writeln!(o, "Violations: none.\n");
        } else {
            let _ = writeln!(
                o,
                "| Session | Symbol | Check | Detail |\n|---|---|---|---|"
            );
            for v in &g.violations {
                let _ = writeln!(
                    o,
                    "| {} | {} | {} | {} |",
                    v.session,
                    v.symbol,
                    v.check,
                    cell(&v.detail)
                );
            }
            let _ = writeln!(o);
        }
        if !g.rr_flags.is_empty() {
            let _ = writeln!(
                o,
                "Stated `geometry_rr` differs from the recomputed by more than the rounding of its inputs allows, ({d} + rr x {d}) / risk + {s} (flagged, not gated):\n",
                d = show(G1_DIFF_ROUNDING),
                s = show(G1_STATED_ROUNDING)
            );
            let _ = writeln!(
                o,
                "| Session | Symbol | Stated | Recomputed |\n|---|---|---|---|"
            );
            for f in &g.rr_flags {
                let _ = writeln!(
                    o,
                    "| {} | {} | {} | {} |",
                    f.session,
                    f.symbol,
                    show(f.stated),
                    show(f.recomputed)
                );
            }
            let _ = writeln!(o);
        }
    }

    fn md_g2(&self, o: &mut String) {
        let g = &self.g2;
        let _ = writeln!(o, "## G2, exclusion recall: {}\n", pass_fail(g.pass));
        let _ = writeln!(
            o,
            "| Category | List A rows (pairs) | Handled | Recall | Needs | Result | List B rows (pairs) | Handled | Recall |\n|---|---|---|---|---|---|---|---|---|"
        );
        let r = |x: Option<Decimal>| x.map_or("n/a".into(), pct);
        for c in &g.categories {
            let _ = writeln!(
                o,
                "| {} | {} ({}) | {} | {} | >= {} | {} | {} ({}) | {} | {} |",
                c.category.label(),
                c.list_a.rows,
                c.list_a.pairs,
                c.list_a.handled,
                r(c.list_a.recall),
                pct(c.min_recall),
                pass_fail(c.pass),
                c.list_b.rows,
                c.list_b.pairs,
                c.list_b.handled,
                r(c.list_b.recall)
            );
        }
        let _ = writeln!(o, "\nUnclassified (no thesis): {}.\n", {
            let u = list(&self.population.unclassified);
            if u.is_empty() {
                "none".to_string()
            } else {
                u
            }
        });
        for c in &g.categories {
            for (name, rec) in [("list A", &c.list_a), ("list B", &c.list_b)] {
                let _ = writeln!(o, "**{}, {name}:**\n", c.category.label());
                if rec.members.is_empty() {
                    let _ = writeln!(o, "none\n");
                    continue;
                }
                let _ = writeln!(
                    o,
                    "| Row | Handled | swing_v1 at its session |\n|---|---|---|"
                );
                for m in &rec.members {
                    let _ = writeln!(
                        o,
                        "| {} | {} | {} |",
                        m.row,
                        if m.handled { "yes" } else { "NO" },
                        cell(&m.swing)
                    );
                }
                let _ = writeln!(o);
            }
        }
        let _ = writeln!(
            o,
            "**Named cases** (every session either funnel met the symbol):\n\n| Symbol | Session | movers_v1 | swing_v1 |\n|---|---|---|---|"
        );
        for n in &g.named {
            let _ = writeln!(
                o,
                "| {} | {} | {} | {} |",
                n.symbol,
                n.session,
                cell(&n.movers),
                cell(&n.swing)
            );
        }
        let met: BTreeSet<&str> = g.named.iter().map(|n| n.symbol.as_str()).collect();
        let unmet: Vec<&str> = NAMED_CASES
            .iter()
            .copied()
            .filter(|s| !met.contains(s))
            .collect();
        if !unmet.is_empty() {
            let _ = writeln!(o, "\nNot met in any session: {}.", unmet.join(" "));
        }
        let _ = writeln!(o);
    }

    fn md_g3(&self, o: &mut String) {
        let g = &self.g3;
        let _ = writeln!(
            o,
            "## G3, the pool: {} ({} candidates on the census sessions)\n",
            pass_fail(g.pass),
            g.candidates
        );
        let _ = writeln!(o, "| Metric | Value | Needs | Result |\n|---|---|---|---|");
        for m in &g.metrics {
            let _ = writeln!(
                o,
                "| {} | {} | {} | {} |",
                cell(m.name),
                cell(&m.value),
                m.needs,
                pass_fail(m.pass)
            );
        }
        let _ = writeln!(
            o,
            "\nMetrics: {} (at least {G3_MIN_METRICS} of 5). Yield: {}.\n",
            pass_fail(g.metrics_pass),
            pass_fail(g.yield_pass)
        );
        let _ = writeln!(
            o,
            "| Yield check | Value | Needs | Result |\n|---|---|---|---|"
        );
        for m in &g.yield_checks {
            let _ = writeln!(
                o,
                "| {} | {} | {} | {} |",
                m.name,
                m.value,
                m.needs,
                pass_fail(m.pass)
            );
        }
        let _ = writeln!(
            o,
            "\n| Session | Candidates | Gated | Note |\n|---|---|---|---|"
        );
        for r in &g.per_session {
            let _ = writeln!(
                o,
                "| {} | {} | {} | {} |",
                r.session,
                r.candidates,
                if r.gated { "yes" } else { "no" },
                cell(r.error.as_deref().unwrap_or(""))
            );
        }
        let _ = writeln!(o);
    }

    fn md_listed_ahead(&self, o: &mut String) {
        let la = &self.listed_ahead;
        let _ = writeln!(
            o,
            "## If Alpaca had listed them by the scan morning (sensitivity, never gated)\n\nThe replay answers the swing funnel's corporate actions as processed by the scan morning. A merger processed later was unseeable then (Alpaca lists one only once processed); any other kind may have been listed ahead, and a live scan that saw one would not have posted the candidate it names. {} such actions, dated in the funnel's windows, name {} swing candidates. With those candidates removed (the one the live walk would have posted in its place is not known):\n",
            la.actions.len(),
            la.candidates.len()
        );
        let g = &la.g3_removed;
        let metrics = |g: &G3| {
            format!(
                "{} of 5 metrics, {}",
                g.metrics.iter().filter(|m| m.pass).count(),
                pass_fail(g.metrics_pass)
            )
        };
        let _ = writeln!(
            o,
            "| Criterion | As run | Those candidates removed |\n|---|---|---|"
        );
        let _ = writeln!(
            o,
            "| G1 corporate-action clause | {} violations | {} violations |",
            la.g1_ca_violations, la.g1_ca_violations_removed
        );
        let _ = writeln!(o, "| G3 metrics | {} | {} |", metrics(&self.g3), metrics(g));
        for (as_run, removed) in self.g3.metrics.iter().zip(&g.metrics) {
            let _ = writeln!(
                o,
                "| - {} | {} | {} |",
                cell(as_run.name),
                cell(&as_run.value),
                cell(&removed.value)
            );
        }
        let _ = writeln!(
            o,
            "| Yield | {} | {} |",
            pass_fail(self.g3.yield_pass),
            pass_fail(g.yield_pass)
        );
        for (as_run, removed) in self.g3.yield_checks.iter().zip(&g.yield_checks) {
            let _ = writeln!(
                o,
                "| - {} | {} | {} |",
                as_run.name, as_run.value, removed.value
            );
        }
        let _ = writeln!(
            o,
            "| G3 with yield | {} | {} |\n",
            pass_fail(self.g3.pass),
            pass_fail(g.pass)
        );
        if la.actions.is_empty() {
            let _ = writeln!(o, "No action listed ahead names a swing candidate.\n");
            return;
        }
        let _ = writeln!(
            o,
            "| Session | Symbol | Kind | Date | Processed |\n|---|---|---|---|---|"
        );
        for a in &la.actions {
            let _ = writeln!(
                o,
                "| {} | {} | {} | {} | {} |",
                a.session, a.symbol, a.kind, a.date, a.process_date
            );
        }
        let _ = writeln!(o);
    }

    fn md_g4(&self, o: &mut String) {
        let _ = writeln!(
            o,
            "## G4, hindsight (reported, never gated)\n\nFirst touch within {G4_WINDOW} sessions of +{} ATR against -{} ATR from the session close (both in one session is the stop); ATR = the candidate's ATR% of the forward close. N counts target, stop and complete no-touch windows; incomplete windows and missing data are apart. Band = ±{}·√(p(1−p)/N).\n",
            show(G4_TARGET_ATR),
            show(G4_STOP_ATR),
            show(G4_Z)
        );
        for (title, rows) in [
            ("swing_v1 candidates, by setup and side", &self.g4.swing),
            ("movers_v1 replay sets, both ways", &self.g4.movers),
            ("the stored census rows, both ways", &self.g4.stored),
        ] {
            let _ = writeln!(
                o,
                "**{title}:**\n\n| Group | N | Target | Stop | Neither | Hit rate | ± band | Incomplete | No data |\n|---|---|---|---|---|---|---|---|---|"
            );
            for r in rows {
                let _ = writeln!(
                    o,
                    "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                    cell(&r.group),
                    r.n,
                    r.target,
                    r.stop,
                    r.neither,
                    r.hit_rate.map_or("n/a".into(), pct),
                    r.band.map_or("n/a".into(), pct),
                    r.incomplete,
                    r.no_data
                );
            }
            let _ = writeln!(o);
        }
    }

    fn md_ops(&self, o: &mut String) {
        let ops = &self.ops;
        let _ = writeln!(
            o,
            "## Operations\n\nPer scan: at most {OPS_MAX_CALLS} vendor calls and {OPS_MAX_SECS} s; {} over. Peak RSS: {}.\n",
            ops.over_budget,
            kb(ops.peak_rss_kb)
        );
        let _ = writeln!(
            o,
            "| Session | Funnel | Calls | Massive | Alpaca | Finnhub | Redis | Seconds | Within | Splits undone | CA processed later, left out |\n|---|---|---|---|---|---|---|---|---|---|---|"
        );
        for r in &ops.rows {
            let _ = writeln!(
                o,
                "| {} | {} | {} | {} | {} | {} | {} | {:.1} | {} | {} | {} |",
                r.session,
                r.funnel,
                r.calls.total(),
                r.calls.massive,
                r.calls.alpaca,
                r.calls.finnhub,
                r.calls.redis,
                r.secs,
                if r.within { "yes" } else { "NO" },
                r.splits_undone,
                r.ca_hindsight_excluded
                    .map_or("-".to_string(), |n| n.to_string())
            );
        }
        let _ = writeln!(o);
    }

    fn md_splits(&self, o: &mut String) {
        let s = &self.splits;
        let _ = writeln!(o, "## Split basis (decision 7)\n\n{}.\n", s.conclusion);
        if s.checks.is_empty() {
            return;
        }
        let _ = writeln!(
            o,
            "| Symbol | Ex-date | close_on / close_before | old / new | Basis |\n|---|---|---|---|---|"
        );
        for c in &s.checks {
            let _ = writeln!(
                o,
                "| {} | {} | {} | {} | {:?} |",
                c.symbol,
                c.ex_date,
                show_opt(c.ratio),
                show_opt(c.unadjusted_ratio),
                c.basis
            );
        }
        let _ = writeln!(o);
    }

    fn md_top5(&self, o: &mut String) {
        let _ = writeln!(
            o,
            "## Both funnels' top 5, side by side\n\n| Session | movers_v1 | swing_v1 |\n|---|---|---|"
        );
        let show_picks = |picks: &[Pick], error: &Option<String>| {
            if let Some(e) = error {
                return e.clone();
            }
            picks
                .iter()
                .map(|p| {
                    let mut s = p.symbol.clone();
                    match (&p.setup, &p.hint) {
                        (Some(setup), Some(h)) => {
                            let _ = write!(s, " ({setup} {h})");
                        }
                        (Some(setup), None) => {
                            let _ = write!(s, " ({setup})");
                        }
                        (None, Some(h)) => {
                            let _ = write!(s, " ({h})");
                        }
                        (None, None) => {}
                    }
                    s
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        for t in &self.top5 {
            let _ = writeln!(
                o,
                "| {} | {} | {} |",
                t.session,
                cell(&show_picks(&t.movers, &t.movers_error)),
                cell(&show_picks(&t.swing, &t.swing_error))
            );
        }
        let _ = writeln!(o);
    }
}

#[cfg(test)]
mod tests {
    //! Synthetic lines and ideas, built in code (not wire captures): each
    //! criterion's pass and fail edges. The real census body is read only
    //! by the `CENSUS_BODY` test, from outside the repo.

    use super::*;
    use crate::dryrun::lines::{
        Explain, MoversCut, SplitCheckLine, SplitUndone, TodayInputs, Twice,
    };
    use crate::scan::r6;
    use serde_json::json;

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    /// The scheduled post of `session`: the next weekday's 08:30 New York.
    fn post_of(session: NaiveDate) -> DateTime<Utc> {
        ny(next_weekday(session), SCHEDULED_POST_ET).unwrap()
    }

    fn mfacts(mover: bool) -> Value {
        json!({"price": "12.5", "change_pct": "30.1", "volume": "1000000.5",
               "composite": "40.2", "is_top_mover": mover,
               "signals": {"atr_14_pct": "8.5"}})
    }

    fn row(
        symbol: &str,
        session: NaiveDate,
        created: DateTime<Utc>,
        rank: &str,
        facts: Value,
    ) -> Value {
        json!({"id": format!("idea_{symbol}_{session}_{}", created.timestamp()),
               "symbol": symbol, "origin": "scan", "scan_date": session,
               "rank_score": rank, "rank_facts": facts, "status": "rejected",
               "status_reason": "research manager: no trade. nothing here",
               "expires_at": created + Duration::hours(24), "created_at": created,
               "updated_at": created + Duration::minutes(2)})
    }

    fn adhoc(symbol: &str, status: &str, created: DateTime<Utc>, updated: DateTime<Utc>) -> Value {
        json!({"id": format!("idea_adhoc_{symbol}_{}", created.timestamp()),
               "symbol": symbol, "origin": "adhoc", "scan_date": null,
               "rank_score": null, "rank_facts": null, "status": status,
               "status_reason": null, "expires_at": created + Duration::hours(24),
               "created_at": created, "updated_at": updated})
    }

    fn cand(symbol: &str, hint: Option<&str>, rank: &str, facts: Value) -> Value {
        json!({"symbol": symbol, "direction_hint": hint, "rank_score": rank, "rank_facts": facts})
    }

    fn scan_line(session: NaiveDate, funnel: &str, cands: Vec<Value>) -> SessionLine {
        let movers = funnel == funnel::MOVERS_V1;
        SessionLine {
            session,
            scan_day: next_weekday(session),
            now: post_of(session),
            funnel: funnel.to_string(),
            walk_top_n: if movers { 15 } else { 5 },
            top_n: 5,
            req: Some(
                json!({"scan_date": session, "universe": 100, "ranked": cands.len(),
                             "candidates": cands, "dropped": {}}),
            ),
            error: None,
            explain: BTreeMap::new(),
            post_shortlist_drops: Vec::new(),
            movers: None,
            splits_undone: Vec::new(),
            ca_hindsight_excluded: None,
            ca_listed_ahead: None,
            calls: Calls {
                massive: 2,
                alpaca: 40,
                finnhub: 1,
                redis: 0,
            },
            secs: 9.5,
        }
    }

    /// A movers walk: `walk` in order, the stored facts on each, and the
    /// reconstructed list naming `movers`.
    fn movers_line(session: NaiveDate, walk: &[&str], movers: &[&str]) -> SessionLine {
        let cands = walk
            .iter()
            .enumerate()
            .map(|(i, s)| cand(s, None, &format!("{}", 100 - i), mfacts(movers.contains(s))))
            .collect();
        let mut line = scan_line(session, funnel::MOVERS_V1, cands);
        line.movers = Some(MoversCut {
            symbols: movers.iter().map(|s| s.to_string()).collect(),
            gainer_cut_pct: Some(dec!(39.65)),
            loser_cut_pct: None,
        });
        line
    }

    fn good_twice() -> Twice {
        Twice {
            checked: true,
            identical: true,
            differing: Vec::new(),
            pass2_vendor_calls: 0,
        }
    }

    fn run_line(twice: Twice) -> Line {
        Line::Run(RunLine {
            from: CENSUS_FIRST,
            to: d("2026-10-23"),
            sessions: 16,
            secs_total: 400.5,
            peak_rss_kb: Some(150_000),
            calls_total: Calls::default(),
            twice,
            config: BTreeMap::new(),
            today_inputs: TodayInputs {
                asset_list: "today".into(),
                universe_facts: "today".into(),
                earnings_calendar: Some("today".into()),
                asset_count: Some(14_400),
            },
        })
    }

    fn log_of(lines: &[Line]) -> String {
        lines
            .iter()
            .map(|l| format!("2026-10-24T12:00:00.0000000Z {}", l.to_log_line().unwrap()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn body_of(ideas: Vec<Value>) -> String {
        json!({ "ideas": ideas }).to_string()
    }

    /// Five stored rows for `session` at its scheduled post, in `stored`
    /// order (rank scores descending), with their stored mover flags.
    fn stored_post(session: NaiveDate, stored: &[(&str, bool)]) -> Vec<Value> {
        let post = post_of(session);
        stored
            .iter()
            .enumerate()
            .map(|(i, (s, mover))| {
                row(
                    s,
                    session,
                    post + Duration::milliseconds(i as i64 * 3),
                    &format!("{}", 1000 - i),
                    mfacts(*mover),
                )
            })
            .collect()
    }

    fn compare(lines: &[Line], ideas: Vec<Value>) -> Report {
        run_compare(&log_of(lines), &body_of(ideas)).unwrap()
    }

    fn session_of(r: &Report, s: NaiveDate) -> &G0Session {
        r.g0.sessions.iter().find(|x| x.session == s).unwrap()
    }

    const ABCDE: [(&str, bool); 5] = [
        ("A", true),
        ("B", true),
        ("C", false),
        ("D", false),
        ("E", false),
    ];

    // ---------- G0 ----------

    #[test]
    fn g0_reproduces_a_session_exactly() {
        let s = d("2026-10-02");
        let walk = [
            "B", "A", "C", "E", "D", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O",
        ];
        let r = compare(
            &[Line::Session(movers_line(s, &walk, &["A", "B"]))],
            stored_post(s, &ABCDE),
        );
        let g = session_of(&r, s);
        assert_eq!(g.outcome, G0Outcome::Exact, "{g:?}");
        assert_eq!(g.stored, ["A", "B", "C", "D", "E"]);
        assert_eq!(g.post_at, Some(post_of(s)));
        assert!(g.named.is_empty() && g.causes.is_empty() && g.fact_mismatches.is_empty());
        assert_eq!(r.g0.movers.scheduled_agree, 5);
        assert_eq!(r.g0.movers.scheduled_total, 5);
    }

    #[test]
    fn g0_aligns_past_a_named_cooldown_extra() {
        let s = d("2026-10-02");
        let post = post_of(s);
        // X was rejected (ad hoc) exactly the cooldown before the post; Y is
        // open; Z has no stored idea; W's rejection is a second too old; V
        // failed, which starts no cooldown.
        let walk = ["A", "X", "B", "Y", "C", "Z", "W", "V", "D", "E", "K"];
        let mut ideas = stored_post(s, &ABCDE);
        let cooldown = Duration::hours(COOLDOWN_HOURS);
        ideas.push(adhoc(
            "X",
            "rejected",
            post - Duration::hours(6),
            post - cooldown,
        ));
        ideas.push(adhoc(
            "Y",
            "analyzed",
            post - Duration::hours(1),
            post - Duration::minutes(50),
        ));
        ideas.push(adhoc(
            "W",
            "rejected",
            post - Duration::hours(6),
            post - cooldown - Duration::seconds(1),
        ));
        ideas.push(adhoc(
            "V",
            "failed",
            post - Duration::hours(2),
            post - Duration::hours(1),
        ));
        let r = compare(&[Line::Session(movers_line(s, &walk, &["A", "B"]))], ideas);
        let g = session_of(&r, s);
        assert_eq!(g.outcome, G0Outcome::Aligned, "{g:?}");
        let named: Vec<(&str, &str)> = g
            .named
            .iter()
            .map(|n| (n.symbol.as_str(), n.reason))
            .collect();
        assert_eq!(
            named,
            [
                ("X", unseen::COOLDOWN),
                ("Y", unseen::ALREADY_OPEN),
                ("Z", unseen::SPREAD_OR_HELD),
                ("W", unseen::SPREAD_OR_HELD),
                ("V", unseen::SPREAD_OR_HELD),
            ]
        );
        assert!(g.causes.is_empty());
    }

    #[test]
    fn already_open_needs_the_idea_open_and_unexpired_at_the_post() {
        let post = post_of(d("2026-10-02"));
        let ideas = vec![
            // Closed only after the post: it was open at it.
            adhoc(
                "LATE",
                "rejected",
                post - Duration::hours(1),
                post + Duration::minutes(5),
            ),
            // Created after the post.
            adhoc(
                "AFTER",
                "pending",
                post + Duration::minutes(1),
                post + Duration::minutes(1),
            ),
            // Expired before the post (an analyzed idea's 16:00 expiry).
            json!({"id": "idea_old", "symbol": "OLD", "origin": "adhoc", "status": "expired",
                   "expires_at": post - Duration::hours(16), "created_at": post - Duration::hours(30),
                   "updated_at": post - Duration::hours(16)}),
        ];
        let stored = Stored::new(read_ideas(&body_of(ideas)).unwrap());
        assert_eq!(stored.unseen_drop("LATE", post), unseen::ALREADY_OPEN);
        assert_eq!(stored.unseen_drop("AFTER", post), unseen::SPREAD_OR_HELD);
        assert_eq!(stored.unseen_drop("OLD", post), unseen::SPREAD_OR_HELD);
    }

    #[test]
    fn g0_misses_on_a_mover_mismatch_and_names_it() {
        let s = d("2026-10-02");
        // E was a mover live (+1000) but the rebuilt list lacks it, so the
        // replay never reached it.
        let stored = [
            ("A", true),
            ("B", true),
            ("C", false),
            ("D", false),
            ("E", true),
        ];
        let walk = [
            "A", "B", "C", "D", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P",
        ];
        let mut line = movers_line(s, &walk, &["A", "B"]);
        line.explain.insert(
            "E".into(),
            Explain {
                fate: Fate::NotReached,
                reasons: Vec::new(),
                rank: None,
            },
        );
        let r = compare(&[Line::Session(line)], stored_post(s, &stored));
        let g = session_of(&r, s);
        assert_eq!(g.outcome, G0Outcome::Miss, "{g:?}");
        assert_eq!(g.causes, ["E: ranked below 15", "E: is_top_mover mismatch"]);
        assert_eq!(r.g0.movers.scheduled_agree, 4);
        assert_eq!(
            r.g0.movers.mismatches,
            ["E@2026-10-02: stored true, rebuilt false"]
        );
        assert!(!r.g0.pass);
    }

    /// Every stored symbol in the walk, but one pair out of the stored
    /// order: a miss on the order alone (the top five differ, so it is not
    /// exact; X ahead of the last stored one is named, so only the order
    /// keeps it from aligning).
    #[test]
    fn g0_misses_on_the_order_alone() {
        let s = d("2026-10-02");
        let walk = ["A", "X", "C", "B", "D", "E", "F"];
        let r = compare(
            &[Line::Session(movers_line(s, &walk, &["A", "B"]))],
            stored_post(s, &ABCDE),
        );
        let g = session_of(&r, s);
        assert_eq!(g.outcome, G0Outcome::Miss, "{g:?}");
        assert_eq!(
            g.causes,
            ["out of order: stored A > B > C > D > E, replay A > C > B > D > E"]
        );
        assert_eq!(g.named.len(), 1);
        assert_eq!(r.g0.reproduced, 0);
    }

    #[test]
    fn g0_names_a_news_drop_and_an_order_flip() {
        let s = d("2026-10-02");
        let walk = ["A", "C", "B", "D", "F"];
        let mut line = movers_line(s, &walk, &["A", "B"]);
        line.post_shortlist_drops = vec![("E".into(), drop_reason::NO_RECENT_NEWS.into())];
        let r = compare(&[Line::Session(line)], stored_post(s, &ABCDE));
        let g = session_of(&r, s);
        assert_eq!(g.outcome, G0Outcome::Miss);
        assert_eq!(
            g.causes,
            [
                "E: dropped (no_recent_news (news differs))",
                "out of order: stored A > B > C > D > E, replay A > C > B > D"
            ]
        );
    }

    /// The earnings calendar is today's: a stored symbol the replay dropped
    /// for its blackout is a miss named as today's calendar, as a news drop
    /// is named "news differs". The run line says the calendar was today's.
    #[test]
    fn g0_names_an_earnings_blackout_miss_as_todays_calendar() {
        let s = d("2026-10-02");
        let walk = ["A", "B", "C", "D", "F"];
        let mut line = movers_line(s, &walk, &["A", "B"]);
        line.explain.insert(
            "E".into(),
            Explain {
                fate: Fate::Dropped,
                reasons: vec![drop_reason::EARNINGS_BLACKOUT.into()],
                rank: None,
            },
        );
        let r = compare(
            &[Line::Session(line), run_line(good_twice())],
            stored_post(s, &ABCDE),
        );
        let g = session_of(&r, s);
        assert_eq!(g.outcome, G0Outcome::Miss);
        assert_eq!(
            g.causes,
            ["E: dropped (earnings_blackout (today's calendar))"]
        );
        assert!(r.markdown().contains(
            "Today's inputs, not each session's: asset list today, universe facts today, earnings calendar today,"
        ));
    }

    #[test]
    fn g0_names_each_fact_that_differs_at_six_places() {
        let s = d("2026-10-02");
        let walk = ["A", "B", "C", "D", "E"];
        let mut line = movers_line(s, &walk, &["A", "B"]);
        let req = line.req.as_mut().unwrap();
        // Equal to 6 places: not a mismatch.
        req["candidates"][0]["rank_facts"]["price"] = json!("12.5000004");
        // A split left undone shows in price and volume.
        req["candidates"][1]["rank_facts"]["price"] = json!("750");
        req["candidates"][1]["rank_facts"]["volume"] = json!("16666.675");
        req["candidates"][2]["rank_facts"]["signals"]["atr_14_pct"] = json!("8.6");
        // The splits the replay undid on these symbols are shown beside
        // them; others are not.
        line.splits_undone = ["B", "ZZZ"]
            .iter()
            .map(|sym| SplitUndone {
                symbol: sym.to_string(),
                ex_date: d("2026-10-19"),
                factor: dec!(1) / dec!(60),
            })
            .collect();
        let r = compare(&[Line::Session(line)], stored_post(s, &ABCDE));
        let g = session_of(&r, s);
        assert_eq!(g.outcome, G0Outcome::Exact);
        let found: Vec<(&str, &str, &str)> = g
            .fact_mismatches
            .iter()
            .map(|m| (m.symbol.as_str(), m.field, m.hint))
            .collect();
        assert_eq!(
            found,
            [
                ("B", "price", SPLIT_OR_REVISION),
                ("B", "volume", SPLIT_OR_REVISION),
                ("C", "signals.atr_14_pct", "bars window")
            ]
        );
        assert_eq!(g.splits_undone, ["B 2026-10-19 x0.016667"]);
        assert_eq!(r.ops.rows[0].splits_undone, 2);
    }

    #[test]
    fn g0_lists_re_scans_apart_from_the_scheduled_post() {
        let s = d("2026-10-02");
        let mut ideas = stored_post(s, &ABCDE);
        let later = post_of(s) + Duration::minutes(73);
        ideas.push(row("P", s, later, "1500", mfacts(true)));
        ideas.push(row(
            "Q",
            s,
            later + Duration::milliseconds(4),
            "1400",
            mfacts(true),
        ));
        let walk = ["A", "B", "C", "D", "E"];
        let r = compare(&[Line::Session(movers_line(s, &walk, &["A", "B"]))], ideas);
        let g = session_of(&r, s);
        assert_eq!(g.outcome, G0Outcome::Exact);
        assert_eq!(g.rescans.len(), 1);
        assert_eq!(g.rescans[0].symbols, ["P", "Q"]);
        assert_eq!(r.g0.movers.rescan_total, 2);
        assert_eq!(r.g0.movers.rescan_agree, 0);
    }

    /// Twelve census sessions, five stored each; the replay reproduces all
    /// but `misses` of them.
    fn census_scenario(misses: usize) -> (Vec<Line>, Vec<Value>) {
        let mut lines = Vec::new();
        let mut ideas = Vec::new();
        for (n, s) in weekdays(CENSUS_FIRST, CENSUS_LAST).into_iter().enumerate() {
            let names: Vec<String> = (0..5).map(|i| format!("S{n}X{i}")).collect();
            let stored: Vec<(&str, bool)> = names.iter().map(|x| (x.as_str(), false)).collect();
            ideas.extend(stored_post(s, &stored));
            let walk: Vec<&str> = if n < misses {
                vec![&names[0], &names[1], &names[2], &names[3]]
            } else {
                names.iter().map(String::as_str).collect()
            };
            lines.push(Line::Session(movers_line(s, &walk, &[])));
        }
        (lines, ideas)
    }

    #[test]
    fn g0_passes_at_ten_of_twelve_and_fails_at_nine() {
        let (lines, ideas) = census_scenario(2);
        let r = compare(&lines, ideas);
        assert_eq!(r.g0.reproduced, 10);
        assert!(r.g0.pass);
        let (lines, ideas) = census_scenario(3);
        let r = compare(&lines, ideas);
        assert_eq!(r.g0.reproduced, 9);
        assert!(!r.g0.pass);
    }

    #[test]
    fn a_session_after_the_census_is_reported_not_gated() {
        let s = d("2026-10-23");
        let r = compare(&[Line::Session(movers_line(s, &["A"], &[]))], Vec::new());
        let g = session_of(&r, s);
        assert!(!g.gated);
        assert_eq!(g.outcome, G0Outcome::NoStoredSet);
        // And a census session with no line is a miss.
        assert_eq!(session_of(&r, CENSUS_FIRST).outcome, G0Outcome::NoReplay);
        assert_eq!(r.g0.reproduced, 0);

        // Nine census sessions reproduced, and 10-20 and 10-21 exactly too:
        // those two are reported, never counted, so G0 stays at 9 and fails.
        let (mut lines, mut ideas) = census_scenario(3);
        for s in [d("2026-10-20"), d("2026-10-21")] {
            let names: Vec<String> = (0..5).map(|i| format!("L{}X{i}", s.day())).collect();
            let stored: Vec<(&str, bool)> = names.iter().map(|x| (x.as_str(), false)).collect();
            ideas.extend(stored_post(s, &stored));
            let walk: Vec<&str> = names.iter().map(String::as_str).collect();
            lines.push(Line::Session(movers_line(s, &walk, &[])));
        }
        let r = compare(&lines, ideas);
        for s in ["2026-10-20", "2026-10-21"] {
            let late = session_of(&r, d(s));
            assert!(!late.gated, "{s}");
            assert_eq!(late.outcome, G0Outcome::Exact, "{s}");
        }
        assert_eq!(r.g0.reproduced, 9);
        assert!(!r.g0.pass);
    }

    // ---------- G1 ----------

    #[allow(clippy::too_many_arguments)]
    fn sfacts(price: &str, level: &str, inv: &str, target: &str, rr: &str, atr14: &str) -> Value {
        json!({"funnel": "swing_v1", "price": price, "change_pct": "1.2",
               "dollar_volume": "50000000",
               "setup": {"name": "trend_pullback", "direction": "long", "level": level,
                         "invalidation": inv, "target_ref": target, "geometry_rr": rr},
               "structure": {"atr14": atr14, "atr_pct": "2.5"},
               "shortable": true, "corporate_actions": [],
               "exclusions_checked": {"asset_list": true, "universe_facts": true,
                                      "corporate_actions": true}})
    }

    /// Price 5, level 5% away, stop 0.5 ATR away, reward to risk 1.5: every
    /// edge exactly on its limit.
    fn edge_facts() -> Value {
        sfacts("5", "4.75", "4.8", "5.3", "1.5", "0.4")
    }

    fn g1_of(cands: Vec<Value>, twice: Twice) -> G1 {
        let s = d("2026-10-21");
        let r = compare(
            &[
                Line::Session(scan_line(s, funnel::SWING_V1, cands)),
                run_line(twice),
            ],
            Vec::new(),
        );
        r.g1
    }

    fn checks(g: &G1) -> Vec<(&str, &str)> {
        g.violations
            .iter()
            .map(|v| (v.symbol.as_str(), v.check))
            .collect()
    }

    #[test]
    fn g1_holds_on_every_limit_exactly() {
        let g = g1_of(
            vec![cand("EDGE", Some("long"), "60", edge_facts())],
            good_twice(),
        );
        assert_eq!(checks(&g), []);
        assert!(g.rr_flags.is_empty());
        assert!(g.pass, "{g:?}");
        assert_eq!((g.candidates, g.ca_checked), (1, 1));
    }

    #[test]
    fn g1_fails_a_hair_past_each_limit() {
        let mut low = edge_facts();
        low["price"] = json!("4.99");
        let mut far = edge_facts();
        far["setup"]["level"] = json!("4.7499");
        let mut tight = edge_facts();
        tight["structure"]["atr14"] = json!("0.4001");
        let g = g1_of(
            vec![
                cand("LOW", Some("long"), "60", low),
                cand("FAR", Some("long"), "59", far),
                cand("TIGHT", Some("long"), "58", tight),
            ],
            good_twice(),
        );
        let found = checks(&g);
        assert!(
            found.contains(&("LOW", check::PRICE_BELOW_FLOOR)),
            "{found:?}"
        );
        assert!(found.contains(&("FAR", check::LEVEL_TOO_FAR)), "{found:?}");
        assert!(
            found.contains(&("TIGHT", check::STOP_TOO_TIGHT)),
            "{found:?}"
        );
        assert!(!g.pass);
    }

    /// The swing funnel admits on its own unrounded geometry, equality
    /// passing, and writes each value rounded to 6 dp. A climax stop
    /// clamped to exactly 0.5 ATR, whose ATR (0.4000007) rounds up to
    /// 0.400001, reads 0.2 from the line against 0.5 x 0.400001 = 0.2000005:
    /// it holds up to the rounding (the review's case, which failed G1).
    #[test]
    fn g1_holds_a_clamped_stop_whose_atr_rounds_up() {
        let (close, atr) = (dec!(10), dec!(0.4000007));
        // The clamp: the stop exactly 0.5 ATR under the close.
        let inv = close - dec!(0.5) * atr;
        let target = dec!(10.7);
        let rr = (target - close) / (close - inv);
        let mut f = sfacts(
            &r6(close).to_string(),
            "9.9",
            &r6(inv).to_string(),
            &r6(target).to_string(),
            &r6(rr).to_string(),
            &r6(atr).to_string(),
        );
        f["setup"]["name"] = json!("climax_reversal");
        assert_eq!(
            (&f["setup"]["invalidation"], &f["structure"]["atr14"]),
            (&json!("9.8"), &json!("0.400001"))
        );
        assert_eq!(f["setup"]["geometry_rr"], json!("3.499994"));
        let g = g1_of(vec![cand("CLMX", Some("long"), "60", f)], good_twice());
        assert_eq!(checks(&g), []);
        // Stated 3.499994 against 3.5 recomputed: inside the rounding.
        assert!(g.rr_flags.is_empty(), "{:?}", g.rr_flags);
        assert!(g.pass, "{g:?}");
    }

    /// Each limit holds on the edge of its rounding allowance and fails
    /// one 6-dp step past it: the stop at risk + 1.5e-6 = 0.5 x atr14, the
    /// reward to risk at (reward + 1e-6) / (risk - 1e-6) = 1.5, the level at
    /// (|level - price| - 1e-6) / price = 5%.
    #[test]
    fn g1_judges_each_limit_up_to_the_rounding_of_its_inputs() {
        let mut stop_on = edge_facts();
        stop_on["structure"]["atr14"] = json!("0.400003");
        let mut stop_past = edge_facts();
        stop_past["structure"]["atr14"] = json!("0.400004");
        // Risk 0.200001: (0.299999 + 1e-6) / (0.200001 - 1e-6) = 1.5.
        let rr_on = sfacts("5", "4.75", "4.799999", "5.299999", "1.5", "0.4");
        let rr_past = sfacts("5", "4.75", "4.799999", "5.299998", "1.5", "0.4");
        let mut level_on = edge_facts();
        level_on["setup"]["level"] = json!("4.749999");
        let mut level_past = edge_facts();
        level_past["setup"]["level"] = json!("4.749998");
        let g = g1_of(
            vec![
                cand("STOPON", Some("long"), "60", stop_on),
                cand("STOPPAST", Some("long"), "59", stop_past),
                cand("RRON", Some("long"), "58", rr_on),
                cand("RRPAST", Some("long"), "57", rr_past),
                cand("LEVELON", Some("long"), "56", level_on),
                cand("LEVELPAST", Some("long"), "55", level_past),
            ],
            good_twice(),
        );
        assert_eq!(
            checks(&g),
            [
                ("STOPPAST", check::STOP_TOO_TIGHT),
                ("RRPAST", check::RR_BELOW_FLOOR),
                ("LEVELPAST", check::LEVEL_TOO_FAR)
            ]
        );
        // A risk within the rounding of zero fails, whatever the reward.
        let flat = sfacts("5", "5", "4.999999", "6", "1000000", "0.000001");
        let g = g1_of(vec![cand("FLAT", Some("long"), "60", flat)], good_twice());
        assert_eq!(checks(&g), [("FLAT", check::RR_BELOW_FLOOR)]);
    }

    /// The stated reward to risk is flagged only past what the rounding of
    /// its inputs allows, `(1e-6 + rr x 1e-6) / risk + 5e-7`. The review's
    /// $12 candidate (stop 0.31 away, stated 2.413793, recomputed from the
    /// 6-dp inputs 0.748277 / 0.31 = 2.4137968) is 3.8e-6 off, inside
    /// 1.15e-5: not flagged. Stated 0.01 high, it is.
    #[test]
    fn g1_flags_a_stated_rr_only_past_the_rounding_of_its_inputs() {
        let honest = sfacts("12", "12", "11.69", "12.748277", "2.413793", "0.5");
        let lying = sfacts("12", "12", "11.69", "12.748277", "2.423797", "0.5");
        let g = g1_of(
            vec![
                cand("HONEST", Some("long"), "60", honest),
                cand("LIAR", Some("long"), "59", lying),
            ],
            good_twice(),
        );
        assert_eq!(checks(&g), []);
        let flagged: Vec<(&str, Decimal)> = g
            .rr_flags
            .iter()
            .map(|f| (f.symbol.as_str(), f.stated))
            .collect();
        assert_eq!(flagged, [("LIAR", dec!(2.423797))]);
        assert_eq!(g.rr_flags[0].recomputed, dec!(2.413796774));
        assert!(rr_flag_bound(dec!(2.413797), dec!(0.31)) > dec!(0.0000038));
    }

    /// A candidate with no setup, one with no `structure.atr14` (the stop
    /// cannot be judged), and one whose corporate actions were checked but
    /// not listed: each fails G1, by its own check.
    #[test]
    fn g1_fails_a_missing_setup_atr_or_action_list() {
        let mut no_setup = edge_facts();
        no_setup["setup"] = json!(null);
        let mut no_atr = edge_facts();
        no_atr["structure"].as_object_mut().unwrap().remove("atr14");
        let mut no_list = edge_facts();
        no_list["corporate_actions"] = json!(null);
        assert_eq!(no_list["exclusions_checked"]["corporate_actions"], true);
        let g = g1_of(
            vec![
                cand("NOSETUP", Some("long"), "60", no_setup),
                cand("NOATR", Some("long"), "59", no_atr),
                cand("NOLIST", Some("long"), "58", no_list),
            ],
            good_twice(),
        );
        assert_eq!(
            checks(&g),
            [
                ("NOSETUP", check::NO_SETUP),
                ("NOATR", check::UNREADABLE),
                ("NOLIST", check::CORPORATE_ACTION_IN_WINDOW)
            ]
        );
        assert!(!g.pass);
    }

    #[test]
    fn g1_recomputes_rr_where_the_stated_one_lies() {
        // Stated 3; the geometry gives |11.2 - 10| / |10 - 9| = 1.2.
        let lying = sfacts("10", "10", "9", "11.2", "3", "1");
        let g = g1_of(vec![cand("LIAR", Some("long"), "60", lying)], good_twice());
        assert_eq!(checks(&g), [("LIAR", check::RR_BELOW_FLOOR)]);
        assert_eq!(g.rr_flags.len(), 1);
        assert_eq!(g.rr_flags[0].stated, dec!(3));
        assert_eq!(g.rr_flags[0].recomputed, dec!(1.2));
        // A stated value that understates a good geometry is flagged, not
        // failed: the gate is on the recomputed one.
        let modest = sfacts("10", "10", "9", "12", "1.5", "1");
        let g = g1_of(
            vec![cand("MODEST", Some("long"), "60", modest)],
            good_twice(),
        );
        assert_eq!(checks(&g), []);
        assert_eq!(g.rr_flags.len(), 1);
    }

    #[test]
    fn g1_admits_a_short_hint_only_where_shortable_is_true() {
        let mut unknown = edge_facts();
        unknown["shortable"] = json!(null);
        let mut no = edge_facts();
        no["shortable"] = json!(false);
        let g = g1_of(
            vec![
                cand("YES", Some("short"), "60", edge_facts()),
                cand("UNKNOWN", Some("short"), "59", unknown.clone()),
                cand("NO", Some("short"), "58", no),
                cand("LONGNO", Some("long"), "57", unknown),
            ],
            good_twice(),
        );
        assert_eq!(
            checks(&g),
            [
                ("UNKNOWN", check::SHORT_NOT_SHORTABLE),
                ("NO", check::SHORT_NOT_SHORTABLE)
            ]
        );
        assert_eq!(g.short_hints, 3);
    }

    #[test]
    fn g1_finds_a_corporate_action_in_the_window_but_not_a_reorganization() {
        let s = d("2026-10-21");
        let with = |actions: Value, checked: bool| {
            let mut f = edge_facts();
            f["corporate_actions"] = actions;
            f["exclusions_checked"]["corporate_actions"] = json!(checked);
            f
        };
        let action = |kind: &str, date: NaiveDate, symbols: &[&str], acquirer: Option<&str>| {
            json!({"kind": kind, "date": date, "process_date": date,
                   "symbols": symbols, "acquirer": acquirer})
        };
        let cands = vec![
            // A spin-off 30 days back and a split 20 ahead: both in.
            cand(
                "SPIN",
                Some("long"),
                "60",
                with(
                    json!([action("spin_off", s - Duration::days(30), &["SPIN"], None)]),
                    true,
                ),
            ),
            cand(
                "AHEAD",
                Some("long"),
                "59",
                with(
                    json!([action(
                        "forward_split",
                        s + Duration::days(20),
                        &["AHEAD"],
                        None
                    )]),
                    true,
                ),
            ),
            // A day outside either end: out.
            cand(
                "OLD",
                Some("long"),
                "58",
                with(
                    json!([
                        action("spin_off", s - Duration::days(31), &["OLD"], None),
                        action("reverse_split", s + Duration::days(21), &["OLD"], None)
                    ]),
                    true,
                ),
            ),
            // A fund reorganization (acquirer among its symbols) and a
            // takeover by another acquirer.
            cand(
                "FUND",
                Some("long"),
                "57",
                with(
                    json!([action("stock_merger", s, &["FUND"], Some("FUND"))]),
                    true,
                ),
            ),
            cand(
                "TAKEN",
                Some("long"),
                "56",
                with(
                    json!([action("cash_merger", s, &["TAKEN"], Some("BUYER"))]),
                    true,
                ),
            ),
            // The feed did not answer: nothing to check.
            cand("DOWN", Some("long"), "55", with(json!(null), false)),
        ];
        let g = g1_of(cands, good_twice());
        assert_eq!(
            checks(&g),
            [
                ("SPIN", check::CORPORATE_ACTION_IN_WINDOW),
                ("AHEAD", check::CORPORATE_ACTION_IN_WINDOW),
                ("TAKEN", check::CORPORATE_ACTION_IN_WINDOW)
            ]
        );
        assert_eq!(g.ca_checked, 5);
    }

    #[test]
    fn g1_needs_twice_identical_with_no_pass_two_calls() {
        let ok = vec![cand("EDGE", Some("long"), "60", edge_facts())];
        assert!(g1_of(ok.clone(), good_twice()).pass);
        let differed = Twice {
            identical: false,
            differing: vec![(d("2026-10-07"), "swing_v1".into())],
            ..good_twice()
        };
        let g = g1_of(ok.clone(), differed);
        assert!(!g.pass);
        assert_eq!(g.twice.detail, "pass 2 differed: 2026-10-07 swing_v1");
        let called = Twice {
            pass2_vendor_calls: 1,
            ..good_twice()
        };
        assert!(!g1_of(ok.clone(), called).pass);
        let unchecked = Twice {
            checked: false,
            ..good_twice()
        };
        assert!(!g1_of(ok.clone(), unchecked).pass);
        // No run line at all.
        let s = d("2026-10-21");
        let r = compare(
            &[Line::Session(scan_line(s, funnel::SWING_V1, ok))],
            Vec::new(),
        );
        assert!(!r.g1.pass);
        assert_eq!(r.g1.twice.detail, "no run line");
    }

    // ---------- G2 ----------

    fn thesis_row(symbol: &str, session: NaiveDate, reason: &str) -> Value {
        let mut r = row(symbol, session, post_of(session), "10", mfacts(false));
        r["status_reason"] = json!(format!("research manager: no trade. {reason}"));
        r
    }

    #[test]
    fn g2_recall_meets_its_floor_exactly_and_fails_below() {
        let s = d("2026-10-02");
        let ideas: Vec<Value> = (0..10)
            .map(|i| thesis_row(&format!("CA{i}"), s, "a spin-off repricing"))
            .chain([
                thesis_row("NSL", s, "the short is right but it is not shortable"),
                thesis_row("NSS", s, "Not shortable either"),
            ])
            .collect();
        let swing = |posted: &[(&str, &str)]| {
            let cands = posted
                .iter()
                .map(|(sym, hint)| cand(sym, Some(hint), "50", edge_facts()))
                .collect();
            Line::Session(scan_line(s, funnel::SWING_V1, cands))
        };
        // One corporate-action row posted (9 of 10 = 90%); the non-shortable
        // posted long only.
        let r = compare(&[swing(&[("CA0", "long"), ("NSL", "long")])], ideas.clone());
        let ca = &r.g2.categories[0];
        assert_eq!(ca.category, Category::CorporateAction);
        assert_eq!((ca.list_a.rows, ca.list_a.handled), (10, 9));
        assert!(ca.pass);
        let ns = &r.g2.categories[1];
        assert_eq!((ns.list_a.rows, ns.list_a.handled), (2, 2));
        assert!(ns.pass);
        // Two posted (80%) fails; one non-shortable posted as a short fails
        // the 100%.
        let r = compare(
            &[swing(&[("CA0", "long"), ("CA1", "long"), ("NSS", "short")])],
            ideas.clone(),
        );
        assert!(!r.g2.categories[0].pass);
        assert!(!r.g2.categories[1].pass);
        assert_eq!(r.g2.categories[1].list_a.handled, 1);
        // No swing line for the session handles nothing.
        let r = compare(&[run_line(good_twice())], ideas);
        assert_eq!(r.g2.categories[0].list_a.handled, 0);
    }

    #[test]
    fn list_a_is_substrings_and_list_b_is_word_bounded() {
        let cat = Category::Illiquid;
        // "nothing" holds "thin": list A's artifact, which its count needs.
        assert!(cat.in_list_a("Nothing supports it"));
        assert!(!cat.in_list_b("Nothing supports it"));
        assert!(cat.in_list_b("a thinly traded name"));
        assert!(cat.in_list_b("a Thin-float microcap"));
        assert!(!cat.in_list_b("the 43.90 target is thin"));
        assert!(cat.in_list_b("liquidity data conflicts with the print"));
        let ca = Category::CorporateAction;
        assert!(ca.in_list_a("the target offers 1.2:1"));
        assert!(!ca.in_list_b("the target offers 1.2:1"));
        assert!(ca.in_list_b("pinned at 19.56 after a $20 takeover bid"));
        assert!(ca.in_list_b("a $1.2B takeout"));
        assert!(!ca.in_list_b("a $1.2B takeovers story"));
        assert!(ca.in_list_b("an all-cash offer"));
        assert!(ca.in_list_b("post-spin"));
        assert!(!ca.in_list_b("the sell-side is split"));
        let ns = Category::NotShortable;
        assert!(ns.in_list_b("it can't be shorted"));
        assert!(ns.in_list_b("Shorting is off the table"));
        assert!(!ns.in_list_b("shortable"));
        let ext = Category::Extended;
        assert!(ext.in_list_a("Stochastic is high"));
        assert!(!ext.in_list_b("Stochastic is high"));
        assert!(ext.in_list_b("overextended and exhausted"));
    }

    /// The real census body, read from outside the repo (it is never
    /// committed): list A reproduces the census's published counts over its
    /// 118 theses, list B map_stored's regex counts, and the population is
    /// the pre-registered one.
    #[test]
    fn list_a_reproduces_the_census_counts() {
        let Ok(path) = std::env::var("CENSUS_BODY") else {
            eprintln!("CENSUS_BODY is unset: skipped (set it to the ideas-census body's path)");
            return;
        };
        let text = std::fs::read_to_string(&path).unwrap();
        let ideas = read_ideas(&text).unwrap();
        let theses: Vec<&str> = ideas
            .iter()
            .filter(|i| i.raw.created_at < CENSUS_READ_AT)
            .filter_map(|i| i.thesis())
            .collect();
        assert_eq!(theses.len(), CENSUS_THESES);
        let count = |f: &dyn Fn(&str) -> bool| theses.iter().filter(|t| f(t)).count();
        for cat in Category::ALL {
            assert_eq!(count(&|t| cat.in_list_a(t)), cat.census_count(), "{cat:?}");
        }
        let list_b: Vec<usize> = Category::ALL
            .iter()
            .map(|cat| count(&|t| cat.in_list_b(t)))
            .collect();
        assert_eq!(list_b, [9, 36, 17, 41]);

        let stored = Stored::new(ideas);
        let p = population(&stored);
        assert!(p.matches, "{p:?}");
        assert_eq!((p.rows, p.pairs, p.theses), (CENSUS_ROWS, CENSUS_PAIRS, 69));
        assert_eq!(p.unclassified, ["PSKY@2026-10-05"]);
        let scan_theses: Vec<&str> = stored.census_rows().filter_map(|i| i.thesis()).collect();
        let by = |f: &dyn Fn(&str) -> bool| scan_theses.iter().filter(|t| f(t)).count();
        let a: Vec<usize> = Category::ALL
            .iter()
            .map(|c| by(&|t| c.in_list_a(t)))
            .collect();
        let b: Vec<usize> = Category::ALL
            .iter()
            .map(|c| by(&|t| c.in_list_b(t)))
            .collect();
        assert_eq!(a, [11, 28, 25, 30]);
        assert_eq!(b, [9, 31, 13, 28]);

        // Every census session's scheduled post holds five; 10-02 and 10-06
        // have their re-scans apart.
        let g = g0(&Run::default(), &stored);
        for s in g.sessions.iter().filter(|s| s.gated) {
            assert_eq!(s.stored.len(), 5, "{}", s.session);
        }
        let rescans = |day: &str| {
            g.sessions
                .iter()
                .find(|s| s.session == d(day))
                .unwrap()
                .rescans
                .iter()
                .map(|p| p.symbols.len())
                .collect::<Vec<_>>()
        };
        assert_eq!(rescans("2026-10-02"), [3, 2]);
        assert_eq!(rescans("2026-10-06"), [5]);
    }

    // ---------- G3 ----------

    /// Swing lines for every census session, `count(n)` candidates on the
    /// n-th, each at `price` and `change_pct`, with a geometry that meets
    /// G1 at that price (stop 5% away, target 7.5%: reward to risk 1.5).
    fn pool(count: impl Fn(usize) -> usize, price: &str, change: &str) -> Vec<Line> {
        let facts = pool_facts(price, change, Some("50000000"));
        weekdays(CENSUS_FIRST, CENSUS_LAST)
            .into_iter()
            .enumerate()
            .map(|(n, s)| {
                let cands = (0..count(n))
                    .map(|i| cand(&format!("P{n}Q{i}"), Some("long"), "50", facts.clone()))
                    .collect();
                Line::Session(scan_line(s, funnel::SWING_V1, cands))
            })
            .collect()
    }

    /// Facts at `price` with a geometry that meets G1 there (stop 5% away,
    /// target 7.5%), `change` and `dollar_volume` (left out when `None`).
    fn pool_facts(price: &str, change: &str, dollar_volume: Option<&str>) -> Value {
        let p: Decimal = price.parse().unwrap();
        let mut f = sfacts(
            price,
            price,
            &(p * dec!(0.95)).to_string(),
            &(p * dec!(1.075)).to_string(),
            "1.5",
            &(p * dec!(0.05)).to_string(),
        );
        f["change_pct"] = json!(change);
        match dollar_volume {
            Some(dv) => f["dollar_volume"] = json!(dv),
            None => {
                f.as_object_mut().unwrap().remove("dollar_volume");
            }
        }
        f
    }

    /// Swing lines for every census session, five candidates each: the
    /// i-th of the n-th session's symbol and facts are `cand_of(n, i)`.
    fn pool_of(cand_of: impl Fn(usize, usize) -> (String, Value)) -> Vec<Line> {
        weekdays(CENSUS_FIRST, CENSUS_LAST)
            .into_iter()
            .enumerate()
            .map(|(n, s)| {
                let cands = (0..5)
                    .map(|i| {
                        let (symbol, facts) = cand_of(n, i);
                        cand(&symbol, Some("long"), "50", facts)
                    })
                    .collect();
                Line::Session(scan_line(s, funnel::SWING_V1, cands))
            })
            .collect()
    }

    /// Sixty candidates, half at $9 moving +2% and half at $10.40 moving
    /// -9%: an even pool, so each median is the mean of the two middle
    /// values, |move| 5.5 (within 6) and price 9.7 (under 10). Either
    /// middle value alone would read 2 or 9, and 9 or 10.4.
    #[test]
    fn g3_medians_average_the_two_middle_values_of_an_even_pool() {
        let lines = pool_of(|n, i| {
            let facts = if (n * 5 + i) % 2 == 0 {
                pool_facts("9", "2", Some("50000000"))
            } else {
                pool_facts("10.4", "-9", Some("50000000"))
            };
            (format!("P{n}Q{i}"), facts)
        });
        let g = compare(&lines, Vec::new()).g3;
        assert_eq!(g.candidates, 60);
        let m = |k: usize| (g.metrics[k].value.as_str(), g.metrics[k].pass);
        assert_eq!(m(0), ("5.5", true));
        assert_eq!(m(1), ("9.7", false));
    }

    /// Every metric exactly on its threshold passes: each |move| 6, each
    /// price $10, each dollar volume $20,000,000; AMOD (a census row's
    /// symbol) on six of the 60 (10%), and 36 distinct symbols (60%).
    #[test]
    fn g3_holds_each_metric_exactly_on_its_threshold() {
        let mut others = 0;
        let names: Vec<String> = (0..60)
            .map(|j| {
                if j % 5 == 0 && j / 5 < 6 {
                    "AMOD".to_string()
                } else {
                    others += 1;
                    format!("R{}", (others - 1) % 35)
                }
            })
            .collect();
        let lines = pool_of(|n, i| {
            (
                names[n * 5 + i].clone(),
                pool_facts("10", "-6", Some("20000000")),
            )
        });
        let ideas = vec![thesis_row("AMOD", CENSUS_FIRST, "a frenzy")];
        let g = compare(&lines, ideas).g3;
        let got: Vec<(&str, bool)> = g
            .metrics
            .iter()
            .map(|m| (m.value.as_str(), m.pass))
            .collect();
        assert_eq!(
            got,
            [
                ("6", true),
                ("10", true),
                ("all 60", true),
                ("6 of 60 (10%)", true),
                ("36 of 60 (60%)", true)
            ]
        );
        assert!(g.pass);
    }

    /// A candidate with no dollar volume fails "every dollar_volume": it
    /// cannot be shown to meet the floor.
    #[test]
    fn g3_fails_every_dollar_volume_on_a_candidate_without_one() {
        let lines = pool_of(|n, i| {
            let dv = ((n, i) != (3, 1)).then_some("50000000");
            (format!("P{n}Q{i}"), pool_facts("20", "2", dv))
        });
        let g = compare(&lines, Vec::new()).g3;
        assert_eq!(
            (g.metrics[2].value.as_str(), g.metrics[2].pass),
            ("below: P3Q1", false)
        );
        // The other four pass: G3 itself still does (4 of 5).
        assert!(g.metrics_pass);
    }

    #[test]
    fn g3_passes_on_four_of_five_and_fails_on_three() {
        let g = compare(&pool(|_| 5, "20", "-2"), Vec::new()).g3;
        assert!(g.metrics.iter().all(|m| m.pass), "{:?}", g.metrics);
        assert!(g.pass);
        // A low median price: four of five.
        let g = compare(&pool(|_| 5, "8", "2"), Vec::new()).g3;
        assert_eq!(g.metrics.iter().filter(|m| m.pass).count(), 4);
        assert!(g.metrics_pass && g.pass);
        // And a large median move: three.
        let g = compare(&pool(|_| 5, "8", "-6.01"), Vec::new()).g3;
        assert_eq!(g.metrics.iter().filter(|m| m.pass).count(), 3);
        assert!(!g.metrics_pass && !g.pass);
    }

    #[test]
    fn g3_counts_the_census_symbols_and_repeats() {
        let mut lines = pool(|_| 5, "20", "2");
        // One census symbol posted on all twelve sessions: 12 of 60 (20%)
        // in the census rows, and 49 distinct (81.7%).
        for line in &mut lines {
            if let Line::Session(s) = line {
                s.req.as_mut().unwrap()["candidates"][0]["symbol"] = json!("AMOD");
            }
        }
        let ideas = vec![thesis_row("AMOD", CENSUS_FIRST, "a frenzy")];
        let g = compare(&lines, ideas).g3;
        assert!(!g.metrics[3].pass);
        assert_eq!(g.metrics[3].value, "12 of 60 (20%)");
        assert!(g.metrics[4].pass);
        assert_eq!(g.metrics[4].value, "49 of 60 (81.7%)");
    }

    #[test]
    fn yield_edges() {
        let yield_of = |count: &dyn Fn(usize) -> usize| {
            compare(&pool(count, "20", "2"), Vec::new()).g3.yield_pass
        };
        // Ten sessions with three or more, every one with one, six with five.
        assert!(yield_of(&|n| match n {
            0..=5 => 5,
            6..=9 => 3,
            _ => 2,
        }));
        // Nine with three or more.
        assert!(!yield_of(&|n| match n {
            0..=5 => 5,
            6..=8 => 3,
            _ => 2,
        }));
        // One session with none.
        assert!(!yield_of(&|n| if n == 11 { 0 } else { 5 }));
        // Five sessions with five.
        assert!(!yield_of(&|n| if n < 5 { 5 } else { 4 }));
    }

    /// The candidates an action listed ahead names are removed in a
    /// sensitivity beside the result, never in it: three on each of three
    /// sessions leaves those with two, so yield fails there while the gated
    /// G3 passes; the one with a corporate-action violation leaves G1's
    /// clause clean once removed.
    #[test]
    fn candidates_named_by_an_action_listed_ahead_are_removed_in_a_sensitivity() {
        let mut lines = pool(|_| 5, "20", "2");
        let census = weekdays(CENSUS_FIRST, CENSUS_LAST);
        for (n, line) in lines.iter_mut().enumerate().take(3) {
            let Line::Session(s) = line else {
                unreachable!()
            };
            s.ca_listed_ahead = Some(
                (0..3)
                    .map(|i| lines::ListedAhead {
                        symbol: format!("P{n}Q{i}"),
                        kind: "forward_split".into(),
                        date: census[n] + Duration::days(14),
                        process_date: census[n] + Duration::days(13),
                    })
                    .collect(),
            );
        }
        // P0Q0 also carries a listed action in its window: a G1 violation.
        if let Line::Session(s) = &mut lines[0] {
            s.req.as_mut().unwrap()["candidates"][0]["rank_facts"]["corporate_actions"] =
                json!([{"kind": "spin_off", "date": CENSUS_FIRST, "symbols": ["P0Q0"]}]);
        }
        lines.push(run_line(good_twice()));
        let r = compare(&lines, Vec::new());
        assert!(r.g3.pass && r.verdict.g3);
        assert_eq!(checks(&r.g1), [("P0Q0", check::CORPORATE_ACTION_IN_WINDOW)]);
        let la = &r.listed_ahead;
        assert_eq!((la.actions.len(), la.candidates.len()), (9, 9));
        assert_eq!(la.candidates[0], (CENSUS_FIRST, "P0Q0".to_string()));
        assert_eq!((la.g1_ca_violations, la.g1_ca_violations_removed), (1, 0));
        let g = &la.g3_removed;
        assert_eq!(g.candidates, 51);
        assert_eq!(g.per_session[0].candidates, 2);
        assert!(!g.yield_pass && !g.pass && g.metrics_pass);
        assert_eq!(g.yield_checks[0].value, "9 of 12");
        let md = r.markdown();
        for want in [
            "## If Alpaca had listed them by the scan morning (sensitivity, never gated)",
            "| G1 corporate-action clause | 1 violations | 0 violations |",
            "| Yield | PASS | FAIL |",
            "| 2026-10-02 | P0Q0 | forward_split | 2026-10-16 | 2026-10-15 |",
        ] {
            assert!(md.contains(want), "{want} missing:\n{md}");
        }
        // Nothing listed ahead: the sensitivity is the result.
        let r = compare(&pool(|_| 5, "20", "2"), Vec::new());
        assert!(r.listed_ahead.candidates.is_empty());
        assert_eq!(r.listed_ahead.g3_removed.candidates, r.g3.candidates);
        assert!(r
            .markdown()
            .contains("No action listed ahead names a swing candidate."));
    }

    // ---------- G4 ----------

    fn fwd(close: Decimal, bars: &[(Decimal, Decimal)], complete: bool) -> ForwardLine {
        ForwardLine {
            session: d("2026-10-02"),
            symbol: "X".into(),
            close,
            prev_close: None,
            bars: bars
                .iter()
                .enumerate()
                .map(|(i, (high, low))| ForwardBar {
                    date: d("2026-10-05") + Duration::days(i as i64),
                    high: *high,
                    low: *low,
                    close,
                })
                .collect(),
            complete,
        }
    }

    #[test]
    fn g4_both_in_one_session_is_the_stop() {
        // Close 100, ATR 2% = 2: target 103, stop 98.
        let atr = Some(dec!(2));
        let quiet = (dec!(101), dec!(99));
        let both = fwd(dec!(100), &[quiet, (dec!(103), dec!(98))], false);
        assert_eq!(first_touch(&both, atr, Side::Long), Outcome::Stop);
        let target = fwd(dec!(100), &[quiet, (dec!(103), dec!(98.01))], false);
        assert_eq!(first_touch(&target, atr, Side::Long), Outcome::Target);
        // Short: target 97, stop 102.
        let short = fwd(dec!(100), &[(dec!(101.99), dec!(97))], false);
        assert_eq!(first_touch(&short, atr, Side::Short), Outcome::Target);
        // The same session is the long's stop (98).
        assert_eq!(first_touch(&short, atr, Side::Long), Outcome::Stop);
        let calm = fwd(dec!(100), &[quiet, quiet], false);
        assert_eq!(first_touch(&calm, atr, Side::Short), Outcome::Incomplete);
        let five = fwd(dec!(100), &[quiet; 5], true);
        assert_eq!(first_touch(&five, atr, Side::Long), Outcome::Neither);
        assert_eq!(first_touch(&five, None, Side::Long), Outcome::NoData);
    }

    #[test]
    fn g4_band_is_z_root_pq_over_n() {
        let row = G4Row::new(
            "long",
            &[
                Outcome::Target,
                Outcome::Stop,
                Outcome::Stop,
                Outcome::Neither,
                Outcome::Incomplete,
                Outcome::NoData,
            ],
        );
        assert_eq!(
            (row.n, row.target, row.incomplete, row.no_data),
            (4, 1, 1, 1)
        );
        assert_eq!(row.hit_rate, Some(dec!(0.25)));
        // 1.96 * sqrt(0.25 * 0.75 / 4) = 0.4244
        assert_eq!(row.band, Some(dec!(0.4244)));
    }

    #[test]
    fn g4_scores_swing_by_setup_and_the_stored_rows_both_ways() {
        let s = CENSUS_FIRST;
        let mut f = edge_facts();
        f["structure"]["atr_pct"] = json!("2");
        let lines = vec![
            Line::Session(scan_line(
                s,
                funnel::SWING_V1,
                vec![cand("UP", Some("long"), "50", f)],
            )),
            Line::Forward(ForwardLine {
                symbol: "UP".into(),
                ..fwd(dec!(100), &[(dec!(103), dec!(99))], false)
            }),
            Line::Forward(ForwardLine {
                symbol: "A".into(),
                ..fwd(dec!(100), &[(dec!(100), dec!(87))], false)
            }),
        ];
        let r = compare(&lines, stored_post(s, &ABCDE[..1]));
        let swing: Vec<(&str, usize)> =
            r.g4.swing
                .iter()
                .map(|x| (x.group.as_str(), x.target))
                .collect();
        assert_eq!(swing, [("trend_pullback long", 1), ("all long", 1)]);
        // A's stored ATR is 8.5%: the 13-point fall is the long's stop and
        // the short's target.
        assert_eq!(
            (r.g4.stored[0].group.as_str(), r.g4.stored[0].stop),
            ("long", 1)
        );
        assert_eq!(
            (r.g4.stored[1].group.as_str(), r.g4.stored[1].target),
            ("short", 1)
        );
    }

    // ---------- the rest ----------

    #[test]
    fn split_checks_say_which_basis_the_bars_were_on() {
        let check = |before: Decimal, on: Decimal| {
            Line::SplitCheck(SplitCheckLine {
                symbol: "AMTD".into(),
                ex_date: d("2026-10-19"),
                old_rate: dec!(60),
                new_rate: dec!(1),
                close_before: before,
                close_on: on,
                before_date: d("2026-10-16"),
            })
        };
        let r = compare(
            &[check(dec!(61), dec!(59)), check(dec!(30), dec!(31))],
            Vec::new(),
        );
        assert_eq!(r.splits.todays_basis, 2);
        assert_eq!(r.splits.undo_right, Some(true));
        let r = compare(&[check(dec!(1.02), dec!(60.5))], Vec::new());
        assert_eq!(r.splits.checks[0].basis, Basis::Unadjusted);
        assert_eq!(r.splits.undo_right, Some(false));
        let r = compare(
            &[check(dec!(1.02), dec!(60.5)), check(dec!(61), dec!(59))],
            Vec::new(),
        );
        assert_eq!(r.splits.undo_right, None);
    }

    #[test]
    fn the_ideas_come_from_a_body_or_a_census_log() {
        let body = body_of(stored_post(CENSUS_FIRST, &ABCDE));
        let log = format!(
            "\u{feff}2026-10-20T22:03:01.1Z now 2026-10-20T22:03:01Z\n\
             2026-10-20T22:03:01.2Z IDEAS_BODY_BEGIN\n\
             2026-10-20T22:03:01.3Z {body}\n\
             2026-10-20T22:03:01.4Z IDEAS_BODY_END\n\
             2026-10-20T22:03:01.5Z -- core GET /ideas/budget\n"
        );
        assert_eq!(read_ideas(&body).unwrap().len(), 5);
        let from_log = read_ideas(&log).unwrap();
        assert_eq!(from_log.len(), 5);
        assert_eq!(from_log[0].funnel, funnel::MOVERS_V1);
        assert!(matches!(
            read_ideas("hello"),
            Err(CompareError::IdeasBody(_))
        ));
    }

    #[test]
    fn a_log_without_data_lines_or_with_a_duplicate_is_refused() {
        let ideas = body_of(Vec::new());
        assert!(matches!(
            run_compare("just tracing\n", &ideas),
            Err(CompareError::NoLines)
        ));
        let line = Line::Session(movers_line(CENSUS_FIRST, &["A"], &[]));
        assert!(matches!(
            run_compare(&log_of(&[line.clone(), line]), &ideas),
            Err(CompareError::DuplicateSession { .. })
        ));
        let mut wrong = movers_line(CENSUS_FIRST, &["A"], &[]);
        wrong.req.as_mut().unwrap()["scan_date"] = json!("2026-10-01");
        assert!(matches!(
            run_compare(&log_of(&[Line::Session(wrong)]), &ideas),
            Err(CompareError::ScanDate { .. })
        ));
    }

    #[test]
    fn go_live_needs_g0_to_g3_and_the_registered_population() {
        // Twelve reproduced sessions of a pool that passes G3, but only 60
        // stored rows: the population is not the registered one.
        let (mut lines, ideas) = census_scenario(0);
        lines.extend(pool(|_| 5, "20", "2"));
        lines.push(run_line(good_twice()));
        let r = compare(&lines, ideas);
        assert!(
            r.verdict.g0 && r.verdict.g1 && r.verdict.g3,
            "{:?}",
            r.verdict
        );
        assert!(!r.verdict.population_matches);
        assert!(!r.verdict.go_live_allowed);
        let md = r.markdown();
        for heading in [
            "## Verdict",
            "## G0, faithfulness: PASS (12 of 12 reproduced)",
            "## G1, structural: PASS",
            "## G2, exclusion recall",
            "## G3, the pool: PASS",
            "## G4, hindsight",
            "## Operations",
            "## Split basis",
            "## Both funnels' top 5, side by side",
            "**Go-live allowed: no**",
        ] {
            assert!(md.contains(heading), "{heading} missing:\n{md}");
        }
    }

    #[test]
    fn a_failed_funnel_is_named_wherever_it_counts() {
        let s = CENSUS_FIRST;
        let mut failed = scan_line(s, funnel::SWING_V1, Vec::new());
        failed.req = None;
        failed.error = Some(contracts::idea_ops::ScanFailure {
            source: "alpaca".into(),
            kind: "upstream".into(),
            status: Some(503),
        });
        let r = compare(
            &[Line::Session(failed), run_line(good_twice())],
            vec![thesis_row("CTVA", s, "the spin-off")],
        );
        assert_eq!(
            r.g1.sessions_failed,
            ["2026-10-02: failed: alpaca upstream 503"]
        );
        // No violation and a good --twice, but the session was never
        // judged: G1 does not pass, and the record says why.
        assert!(r.g1.violations.is_empty() && r.g1.twice.pass);
        assert!(!r.g1.pass && !r.verdict.g1);
        assert_eq!(
            r.g1.not_judged().as_deref(),
            Some("not judged: 1 session failed")
        );
        assert!(r
            .markdown()
            .contains("## G1, structural: FAIL (not judged: 1 session failed)"));
        assert_eq!(
            r.g3.per_session[0].error.as_deref(),
            Some("failed: alpaca upstream 503")
        );
        let member = &r.g2.categories[0].list_a.members[0];
        assert!(!member.handled);
        assert_eq!(member.swing, "failed: alpaca upstream 503");
        assert!(r.markdown().contains("failed: alpaca upstream 503"));
    }
}
