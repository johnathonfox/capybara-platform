//! The dry run's output lines (F-44 D slice 3): the contract between the run
//! (`idea_scan_dryrun run`) and [`compare`](super::compare).
//!
//! Every data line is [`PREFIX`] and one compact JSON object on stdout. The
//! funnels' JSON tracing shares stdout, and the harness's job log puts its
//! own timestamp in front of each line, so a reader takes only what follows
//! the prefix ([`parse_line`]). Four kinds, by `"kind"`:
//!
//! - `session`: one funnel's scan of one session ([`SessionLine`]);
//! - `forward`: one symbol's bars after a session, for G4 ([`ForwardLine`]);
//! - `run`: the whole run, last ([`RunLine`]);
//! - `split_check`: the vendor's basis across one split ([`SplitCheckLine`]).
//!
//! Prices, closes, cuts and factors are decimal strings (money is never a
//! float); seconds and counts are numbers.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use contracts::idea_ops::ScanFailure;

/// What starts every data line the run prints.
pub const PREFIX: &str = "DRYRUN ";

/// One data line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Line {
    Session(SessionLine),
    Forward(ForwardLine),
    Run(RunLine),
    SplitCheck(SplitCheckLine),
}

impl Line {
    /// The line as the run prints it: [`PREFIX`] and the compact JSON.
    pub fn to_log_line(&self) -> Result<String, serde_json::Error> {
        Ok(format!("{PREFIX}{}", serde_json::to_string(self)?))
    }
}

/// One funnel's scan of one session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionLine {
    /// The session scanned (`as_of`, and the request's `scan_date`).
    pub session: NaiveDate,
    /// The New York date the live scan of it ran on: the first weekday
    /// after the session, or the session itself for a scan time at or
    /// after the close (`run::scan_time`).
    pub scan_day: NaiveDate,
    /// The scan's `now`: `scan_day` at `IDEA_SCAN_AT_ET`, New York, as UTC.
    pub now: DateTime<Utc>,
    /// `movers_v1` or `swing_v1` (`contracts::idea_ops::funnel`).
    pub funnel: String,
    /// How far the walk ran: three times `top_n` for movers, so G0 can align
    /// the stored set with it; `top_n` for swing.
    pub walk_top_n: usize,
    /// The live `IDEA_SCAN_TOP_N`; the movers set is the walk's first this
    /// many.
    pub top_n: usize,
    /// The `CandidatesReq` as serde writes it; `None` when the funnel failed.
    pub req: Option<Value>,
    /// Why the funnel failed (`status::failure_of`); `None` when it ran.
    #[serde(default)]
    pub error: Option<ScanFailure>,
    /// Each `--explain` pair of this session, by symbol.
    #[serde(default)]
    pub explain: BTreeMap<String, Explain>,
    /// The drops ledger's entries past stage 1, in the order the funnel met
    /// them: `(symbol, reason)`.
    #[serde(default)]
    pub post_shortlist_drops: Vec<(String, String)>,
    /// The reconstructed movers list (movers funnel only).
    #[serde(default)]
    pub movers: Option<MoversCut>,
    /// The later splits undone on this session's bars.
    #[serde(default)]
    pub splits_undone: Vec<SplitUndone>,
    /// Corporate actions in the session's query window processed after the
    /// scan day, left out of the swing funnel's answer (decision 8; swing
    /// only). A merger among them was unseeable on the scan morning (Alpaca
    /// lists one only once processed); any other kind may have been listed
    /// ahead, and those that name a candidate are [`Self::ca_listed_ahead`].
    #[serde(default)]
    pub ca_hindsight_excluded: Option<u64>,
    /// Swing only: for each candidate, every action left out above that
    /// names it, is not a merger, and is dated in the funnel's windows
    /// `[S - IDEA_SWING_CA_LOOKBACK_DAYS, S + IDEA_SWING_CA_LOOKAHEAD_DAYS]`.
    /// Alpaca lists a split, spin-off, stock dividend, redemption or
    /// worthless removal ahead of processing, so the live scan may have
    /// seen it and dropped the candidate; `compare` reports the criteria
    /// with these candidates removed beside the result. `None` when the
    /// funnel did not come to candidates or never asked for actions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_listed_ahead: Option<Vec<ListedAhead>>,
    /// Every read this scan made, whether the run's memo answered it or a
    /// vendor did: what the scan costs live (the design's per-session
    /// budget). The run line's `calls_total` counts the vendor calls.
    #[serde(default)]
    pub calls: Calls,
    /// Wall-clock seconds the scan took.
    pub secs: f64,
}

/// What became of one `--explain` symbol in one funnel's scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Explain {
    pub fate: Fate,
    /// The ledger's reasons for it (`Drops::explain`); empty unless dropped.
    #[serde(default)]
    pub reasons: Vec<String>,
    /// Its 1-based rank among the candidates; `None` unless a candidate.
    #[serde(default)]
    pub rank: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fate {
    /// Among the candidates.
    Candidate,
    /// The ledger recorded a drop for it.
    Dropped,
    /// In the session's grouped bars, never dropped, not a candidate: the
    /// walk stopped before it.
    NotReached,
    /// No grouped row for it on the session.
    NotInSession,
}

impl Fate {
    pub fn as_str(self) -> &'static str {
        match self {
            Fate::Candidate => "candidate",
            Fate::Dropped => "dropped",
            Fate::NotReached => "not_reached",
            Fate::NotInSession => "not_in_session",
        }
    }
}

/// The movers list rebuilt from the grouped bars (decision 1): the top
/// gainers and losers, and the last percent change that made each side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoversCut {
    pub symbols: Vec<String>,
    /// `None` only when no symbol had a previous close to move from.
    #[serde(default, with = "opt_dec")]
    pub gainer_cut_pct: Option<Decimal>,
    #[serde(default, with = "opt_dec")]
    pub loser_cut_pct: Option<Decimal>,
}

/// A split after the scan day, undone on a session's bars (decision 7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitUndone {
    pub symbol: String,
    pub ex_date: NaiveDate,
    /// What OHLC was multiplied by (`new_rate / old_rate`); volume by its
    /// inverse.
    #[serde(with = "rust_decimal::serde::str")]
    pub factor: Decimal,
}

/// A corporate action processed after a swing scan's day, which Alpaca may
/// have listed by then ([`SessionLine::ca_listed_ahead`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ListedAhead {
    /// The candidate it names.
    pub symbol: String,
    /// The vendor's name for its kind (`forward_split`).
    pub kind: String,
    /// Its own date (the ex-date of a split), which the funnel's rule reads.
    pub date: NaiveDate,
    pub process_date: NaiveDate,
}

/// Vendor calls by source. Redis is counted with them: the design's call
/// budget does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Calls {
    #[serde(default)]
    pub massive: u64,
    #[serde(default)]
    pub alpaca: u64,
    #[serde(default)]
    pub finnhub: u64,
    #[serde(default)]
    pub redis: u64,
}

impl Calls {
    pub fn total(&self) -> u64 {
        self.massive + self.alpaca + self.finnhub + self.redis
    }
}

/// One symbol's grouped bars after a session (G4), as fetched: one basis for
/// the whole window, so no split is undone on them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardLine {
    pub session: NaiveDate,
    pub symbol: String,
    /// The grouped close at the session.
    #[serde(with = "rust_decimal::serde::str")]
    pub close: Decimal,
    /// The grouped close at the session before; `None` without a row.
    #[serde(default, with = "opt_dec")]
    pub prev_close: Option<Decimal>,
    /// Up to five following sessions, oldest first.
    pub bars: Vec<ForwardBar>,
    /// All five following sessions were found.
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardBar {
    pub date: NaiveDate,
    #[serde(with = "rust_decimal::serde::str")]
    pub high: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub low: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub close: Decimal,
}

/// The whole run, printed last.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunLine {
    pub from: NaiveDate,
    pub to: NaiveDate,
    /// Sessions scanned (weekdays with grouped bars).
    pub sessions: usize,
    pub secs_total: f64,
    /// `VmHWM`; `None` where the platform does not say.
    #[serde(default)]
    pub peak_rss_kb: Option<u64>,
    /// Vendor calls the whole run made: a read its memo answered costs none,
    /// and the second pass of `--twice` makes none.
    #[serde(default)]
    pub calls_total: Calls,
    pub twice: Twice,
    /// Every `ScanConfig` and `SwingConfig` knob the run used, as numbers
    /// and strings.
    #[serde(default)]
    pub config: BTreeMap<String, Value>,
    pub today_inputs: TodayInputs,
}

/// The `--twice` determinism check (decision 10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Twice {
    /// `--twice` was given.
    pub checked: bool,
    /// Every session and funnel's request bytes and drops ledger matched.
    #[serde(default)]
    pub identical: bool,
    /// The `(session, funnel)` pairs that did not.
    #[serde(default)]
    pub differing: Vec<(NaiveDate, String)>,
    /// Reads pass 2 asked that pass 1's transcript did not hold. A replay
    /// view never reaches a vendor, so none of these was a vendor call:
    /// each is a read the first pass did not make, and any is a
    /// determinism failure. (The name is the schema's, kept.)
    #[serde(default)]
    pub pass2_vendor_calls: u64,
}

/// The inputs that are today's, not each session's (the design says so of
/// the first two).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodayInputs {
    pub asset_list: String,
    pub universe_facts: String,
    /// Finnhub's earnings calendar, read today for each session's window:
    /// a past window's dates as they finally stood, not as the scan morning
    /// knew them. `None` on a line from before it was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub earnings_calendar: Option<String>,
    /// Active assets listed; `None` when the list did not answer.
    #[serde(default)]
    pub asset_count: Option<u64>,
}

/// Closes either side of one split's ex-date, as fetched: on a today's-basis
/// feed `close_on / close_before` is near 1; unadjusted, near
/// `old_rate / new_rate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitCheckLine {
    pub symbol: String,
    pub ex_date: NaiveDate,
    #[serde(with = "rust_decimal::serde::str")]
    pub old_rate: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub new_rate: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub close_before: Decimal,
    #[serde(with = "rust_decimal::serde::str")]
    pub close_on: Decimal,
    pub before_date: NaiveDate,
}

/// An optional decimal as a string or null. rust_decimal's own
/// `serde::str_option` cannot read a null inside an internally tagged enum
/// (serde buffers the null as a unit, which its visitor refuses), so this
/// reads an optional string and parses it. Written as rust_decimal writes
/// it.
mod opt_dec {
    use std::str::FromStr;

    use rust_decimal::Decimal;
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Decimal>, s: S) -> Result<S::Ok, S::Error> {
        rust_decimal::serde::str_option::serialize(v, s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Decimal>, D::Error> {
        Option::<String>::deserialize(d)?
            .map(|s| {
                Decimal::from_str(&s)
                    .or_else(|_| Decimal::from_scientific(&s))
                    .map_err(D::Error::custom)
            })
            .transpose()
    }
}

/// A data line that did not parse.
#[derive(Debug, thiserror::Error)]
#[error("log line {line}: {source}")]
pub struct LineError {
    /// 1-based.
    pub line: usize,
    #[source]
    pub source: serde_json::Error,
}

/// The data line in one line of a log, if it is one: [`PREFIX`] and the
/// JSON, after an optional byte-order mark and GitHub's timestamp prefix
/// (`2026-10-24T12:00:00.1234567Z `). Anything else (tracing, the
/// harness's own lines) is `None`.
pub fn parse_line(raw: &str) -> Option<Result<Line, serde_json::Error>> {
    let line = strip_log_prefix(raw);
    let json = line.strip_prefix(PREFIX)?;
    Some(serde_json::from_str(json.trim_end()))
}

/// Every data line in a log, in order. A line with the prefix that does not
/// parse is an error, never skipped: the run printed it as data.
pub fn parse_log(log: &str) -> Result<Vec<Line>, LineError> {
    log.lines()
        .enumerate()
        .filter_map(|(i, raw)| {
            parse_line(raw).map(|r| {
                r.map_err(|source| LineError {
                    line: i + 1,
                    source,
                })
            })
        })
        .collect()
}

/// `raw` without a leading byte-order mark and GitHub's job-log timestamp
/// (an RFC 3339 UTC stamp and one space), then leading whitespace.
pub(crate) fn strip_log_prefix(raw: &str) -> &str {
    let s = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let s = match s.split_once(' ') {
        Some((stamp, rest)) if is_log_timestamp(stamp) => rest,
        _ => s,
    };
    s.trim_start()
}

/// `2026-10-24T12:00:00.1234567Z`: a date, `T`, digits, colons and dots,
/// and `Z`.
fn is_log_timestamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() > 11
        && b[..10].iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
        && b[10] == b'T'
        && b[b.len() - 1] == b'Z'
        && b[11..b.len() - 1]
            .iter()
            .all(|c| c.is_ascii_digit() || *c == b':' || *c == b'.')
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;
    use serde_json::json;

    fn d(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    fn session_line() -> SessionLine {
        SessionLine {
            session: d("2026-10-02"),
            scan_day: d("2026-10-05"),
            now: "2026-10-05T12:30:00Z".parse().unwrap(),
            funnel: "movers_v1".into(),
            walk_top_n: 15,
            top_n: 5,
            req: Some(
                json!({"scan_date": "2026-10-02", "universe": 3, "ranked": 1,
                "candidates": [], "dropped": {"held": 1}}),
            ),
            error: None,
            explain: BTreeMap::from([(
                "CTVA".to_string(),
                Explain {
                    fate: Fate::Dropped,
                    reasons: vec!["corporate_action".into()],
                    rank: None,
                },
            )]),
            post_shortlist_drops: vec![("XYZ".into(), "no_recent_news".into())],
            movers: Some(MoversCut {
                symbols: vec!["AMOD".into(), "CTVA".into()],
                gainer_cut_pct: Some(dec!(39.65)),
                loser_cut_pct: Some(dec!(-28.95)),
            }),
            splits_undone: vec![SplitUndone {
                symbol: "AMTD".into(),
                ex_date: d("2026-10-19"),
                factor: dec!(0.016666666666666666666666667),
            }],
            ca_hindsight_excluded: None,
            ca_listed_ahead: None,
            calls: Calls {
                massive: 2,
                alpaca: 41,
                finnhub: 1,
                redis: 0,
            },
            secs: 12.3,
        }
    }

    fn every_kind() -> Vec<Line> {
        vec![
            Line::Session(session_line()),
            Line::Session(SessionLine {
                funnel: "swing_v1".into(),
                walk_top_n: 5,
                req: None,
                error: Some(ScanFailure {
                    source: "massive".into(),
                    kind: "upstream".into(),
                    status: Some(503),
                }),
                movers: None,
                ca_hindsight_excluded: Some(12),
                ca_listed_ahead: Some(vec![ListedAhead {
                    symbol: "QUAL".into(),
                    kind: "forward_split".into(),
                    date: d("2026-11-05"),
                    process_date: d("2026-11-04"),
                }]),
                ..session_line()
            }),
            // A null cut, inside the tagged enum.
            Line::Session(SessionLine {
                movers: Some(MoversCut {
                    symbols: Vec::new(),
                    gainer_cut_pct: None,
                    loser_cut_pct: None,
                }),
                ..session_line()
            }),
            Line::Forward(ForwardLine {
                session: d("2026-10-02"),
                symbol: "CTVA".into(),
                close: dec!(12.5),
                prev_close: None,
                bars: vec![ForwardBar {
                    date: d("2026-10-05"),
                    high: dec!(13.01),
                    low: dec!(12.2),
                    close: dec!(12.9),
                }],
                complete: false,
            }),
            Line::Run(RunLine {
                from: d("2026-10-02"),
                to: d("2026-10-23"),
                sessions: 16,
                secs_total: 431.5,
                peak_rss_kb: Some(181_220),
                calls_total: Calls {
                    massive: 23,
                    alpaca: 900,
                    finnhub: 16,
                    redis: 16,
                },
                twice: Twice {
                    checked: true,
                    identical: false,
                    differing: vec![(d("2026-10-07"), "swing_v1".into())],
                    pass2_vendor_calls: 0,
                },
                config: BTreeMap::from([
                    ("IDEA_SCAN_TOP_N".to_string(), json!(5)),
                    ("IDEA_SWING_MIN_PRICE".to_string(), json!("5")),
                ]),
                today_inputs: TodayInputs {
                    asset_list: "today".into(),
                    universe_facts: "today".into(),
                    earnings_calendar: Some("today".into()),
                    asset_count: Some(14_400),
                },
            }),
            Line::SplitCheck(SplitCheckLine {
                symbol: "AMTD".into(),
                ex_date: d("2026-10-19"),
                old_rate: dec!(60),
                new_rate: dec!(1),
                close_before: dec!(61.2),
                close_on: dec!(60.1),
                before_date: d("2026-10-16"),
            }),
        ]
    }

    #[test]
    fn every_kind_round_trips_through_its_log_line() {
        for line in every_kind() {
            let printed = line.to_log_line().unwrap();
            assert!(printed.starts_with(PREFIX), "{printed}");
            assert!(!printed.contains('\n'), "one line: {printed}");
            let back = parse_line(&printed).expect("a data line").unwrap();
            assert_eq!(back, line, "{printed}");
        }
    }

    #[test]
    fn decimals_are_strings_on_the_wire() {
        let printed = Line::Session(session_line()).to_log_line().unwrap();
        let v: Value = serde_json::from_str(printed.strip_prefix(PREFIX).unwrap()).unwrap();
        assert_eq!(v["kind"], "session");
        assert_eq!(v["movers"]["gainer_cut_pct"], "39.65");
        assert_eq!(
            v["splits_undone"][0]["factor"],
            "0.016666666666666666666666667"
        );
        assert_eq!(v["calls"]["alpaca"], 41);
        // A number where a decimal string belongs is refused, not read as a
        // float.
        let mut v = v;
        v["movers"]["gainer_cut_pct"] = json!(39.65);
        assert!(serde_json::from_value::<Line>(v).is_err());
    }

    /// The plan's schema examples, as written there, parse.
    #[test]
    fn the_plans_examples_parse() {
        let forward = r#"{"kind":"forward","session":"2026-10-02","symbol":"CTVA","close":"25.10","prev_close":null,"bars":[{"date":"2026-10-05","high":"25.9","low":"24.8","close":"25.5"}],"complete":true}"#;
        let split = r#"{"kind":"split_check","symbol":"AMTD","ex_date":"2026-10-19","old_rate":"60","new_rate":"1","close_before":"61","close_on":"60","before_date":"2026-10-16"}"#;
        let session = r#"{"kind":"session","session":"2026-10-02","scan_day":"2026-10-05","now":"2026-10-05T12:30:00Z","funnel":"movers_v1","walk_top_n":15,"top_n":5,"req":null,"error":{"source":"massive","kind":"upstream","status":null},"explain":{"CTVA":{"fate":"dropped","reasons":["corporate_action"],"rank":null}},"post_shortlist_drops":[["XYZ","no_recent_news"]],"movers":{"symbols":["A","B"],"gainer_cut_pct":"39.65","loser_cut_pct":"-28.95"},"splits_undone":[{"symbol":"AMTD","ex_date":"2026-10-19","factor":"0.0166"}],"ca_hindsight_excluded":null,"calls":{"massive":2,"alpaca":41,"finnhub":1,"redis":0},"secs":12.5}"#;
        let run = r#"{"kind":"run","from":"2026-10-02","to":"2026-10-23","sessions":16,"secs_total":400.5,"peak_rss_kb":90000,"calls_total":{"massive":20,"alpaca":800,"finnhub":16,"redis":16},"twice":{"checked":true,"identical":true,"differing":[],"pass2_vendor_calls":0},"config":{"IDEA_SCAN_TOP_N":5},"today_inputs":{"asset_list":"today","universe_facts":"today","asset_count":14400}}"#;
        for json in [forward, split, session, run] {
            let line = parse_line(&format!("{PREFIX}{json}"))
                .expect("a data line")
                .unwrap_or_else(|e| panic!("{e}: {json}"));
            // And what it parses to prints back to the same object.
            let again: Value =
                serde_json::from_str(line.to_log_line().unwrap().strip_prefix(PREFIX).unwrap())
                    .unwrap();
            let orig: Value = serde_json::from_str(json).unwrap();
            assert_eq!(again, orig, "{json}");
        }
    }

    #[test]
    fn a_job_log_line_is_read_past_its_timestamp_and_bom() {
        let json = Line::Forward(ForwardLine {
            session: d("2026-10-02"),
            symbol: "NVDA".into(),
            close: dec!(1),
            prev_close: Some(dec!(1)),
            bars: vec![],
            complete: false,
        })
        .to_log_line()
        .unwrap();
        let log = format!(
            "\u{feff}2026-10-24T12:00:00.1234567Z ::group::scenario\n\
             2026-10-24T12:00:01.0000000Z {{\"level\":\"WARN\",\"fields\":{{\"message\":\"DRYRUN in a message\"}}}}\n\
             2026-10-24T12:00:02.5Z {json}\r\n\
             {json}\n\
             not DRYRUN {{\"kind\":\"forward\"}}\n"
        );
        let lines = parse_log(&log).unwrap();
        assert_eq!(lines.len(), 2);
        assert!(matches!(&lines[0], Line::Forward(f) if f.symbol == "NVDA"));
    }

    #[test]
    fn a_data_line_that_does_not_parse_is_an_error_naming_it() {
        let log = "2026-10-24T12:00:00Z hello\nDRYRUN {\"kind\":\"forward\"}\n";
        let err = parse_log(log).unwrap_err();
        assert_eq!(err.line, 2);
    }

    #[test]
    fn only_a_github_stamp_is_stripped() {
        assert_eq!(
            strip_log_prefix("2026-10-24T12:00:00Z DRYRUN x"),
            "DRYRUN x"
        );
        assert_eq!(strip_log_prefix("DRYRUN x"), "DRYRUN x");
        assert_eq!(
            strip_log_prefix("2026-10-24 DRYRUN x"),
            "2026-10-24 DRYRUN x"
        );
        assert_eq!(strip_log_prefix("  DRYRUN x"), "DRYRUN x");
    }
}
