//! `ScanSpec` (#229): a named scanner screen. Predicates over a scanner row,
//! a sort and a limit; the scanner evaluates every spec over the whole
//! universe each pass and publishes one bounded board per spec and window.
//!
//! The JSON Schema `contracts/schemas/scan_spec_v0.1.schema.json` is the
//! contract; the presets under `contracts/scans/` are validated against it in
//! CI (`scripts/validate_contracts.py`) and parsed strictly here
//! (`deny_unknown_fields`). Evaluation lives here too, behind [`ScanValues`],
//! so there is one definition of what a spec means.
//!
//! **Unknown is not zero.** A predicate on a value the row does not have (no
//! window volume yet, no universe facts, halts not read) excludes the row and
//! counts it as `unmeasured`; a sort on such a value puts the row last.

use std::cmp::Ordering;
use std::str::FromStr;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// The spec format this crate reads.
pub const SPEC_VERSION: &str = "0.1";

/// The presets, compiled in so every service that names a spec agrees on
/// the list. One per file under `contracts/scans/`, named for its file.
const PRESETS: &[(&str, &str)] = &[
    (
        "top-movers",
        include_str!("../../../contracts/scans/top-movers.json"),
    ),
    (
        "gappers-up",
        include_str!("../../../contracts/scans/gappers-up.json"),
    ),
    (
        "gappers-down",
        include_str!("../../../contracts/scans/gappers-down.json"),
    ),
    (
        "volume-surge",
        include_str!("../../../contracts/scans/volume-surge.json"),
    ),
    (
        "big-caps-moving",
        include_str!("../../../contracts/scans/big-caps-moving.json"),
    ),
    (
        "halted",
        include_str!("../../../contracts/scans/halted.json"),
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NumericField {
    /// The board's ranked move, signed: the gap before and during the
    /// session, the change since the close after it.
    MovePct,
    AbsMovePct,
    GapPct,
    Last,
    WindowVol,
    DollarVol,
    VolXAdv20,
    Adv20,
    SpreadPct,
    MarketCapUsd,
    HaltsToday,
}

impl NumericField {
    /// Whether the scanner learns this value only after the window-volume
    /// read, which it makes for a bounded set of rows.
    pub fn needs_volume(self) -> bool {
        matches!(self, Self::WindowVol | Self::DollarVol | Self::VolXAdv20)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextField {
    CapTier,
    Sector,
    HaltState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cmp {
    Gte,
    Gt,
    Lte,
    Lt,
}

/// One condition. Untagged in the JSON: the schema's `oneOf` decides which
/// shape a predicate is, and this mirrors it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Predicate {
    Compare {
        field: NumericField,
        op: Cmp,
        #[serde(with = "rust_decimal::serde::str")]
        value: Decimal,
    },
    In {
        field: TextField,
        op: InOp,
        values: Vec<String>,
    },
    Exists {
        field: AnyField,
        op: ExistsOp,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InOp {
    In,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExistsOp {
    Exists,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AnyField {
    Numeric(NumericField),
    Text(TextField),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sort {
    pub field: NumericField,
    pub direction: Direction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanSpec {
    pub spec_version: String,
    pub name: String,
    pub title: String,
    pub description: String,
    /// `premarket`, `regular`, `afterhours`.
    pub windows: Vec<String>,
    #[serde(rename = "where")]
    pub conditions: Vec<Predicate>,
    pub sort: Sort,
    pub limit: usize,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ScanSpecError {
    #[error("not a spec: {0}")]
    Parse(String),
    #[error("spec_version {0:?} is not {SPEC_VERSION}")]
    Version(String),
    #[error("name {0:?} is not a lowercase slug of 2 to 40 characters")]
    Name(String),
    #[error("limit {0} is outside 1 to 300")]
    Limit(usize),
    #[error("window {0:?} is not premarket, regular or afterhours")]
    Window(String),
    #[error("no windows")]
    NoWindows,
    #[error("an `in` predicate lists no values")]
    EmptyIn,
}

impl ScanSpec {
    /// Parse and check a spec the way the schema does, for the rules serde
    /// alone cannot state.
    pub fn parse(json: &str) -> Result<Self, ScanSpecError> {
        let spec: ScanSpec =
            serde_json::from_str(json).map_err(|e| ScanSpecError::Parse(e.to_string()))?;
        spec.check()?;
        Ok(spec)
    }

    pub fn check(&self) -> Result<(), ScanSpecError> {
        if self.spec_version != SPEC_VERSION {
            return Err(ScanSpecError::Version(self.spec_version.clone()));
        }
        let n = &self.name;
        let slug = (2..=40).contains(&n.len())
            && n.starts_with(|c: char| c.is_ascii_lowercase())
            && n.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !slug {
            return Err(ScanSpecError::Name(n.clone()));
        }
        if !(1..=300).contains(&self.limit) {
            return Err(ScanSpecError::Limit(self.limit));
        }
        if self.windows.is_empty() {
            return Err(ScanSpecError::NoWindows);
        }
        if let Some(w) = self
            .windows
            .iter()
            .find(|w| !matches!(w.as_str(), "premarket" | "regular" | "afterhours"))
        {
            return Err(ScanSpecError::Window(w.clone()));
        }
        if self
            .conditions
            .iter()
            .any(|p| matches!(p, Predicate::In { values, .. } if values.is_empty()))
        {
            return Err(ScanSpecError::EmptyIn);
        }
        Ok(())
    }

    pub fn runs_in(&self, window: &str) -> bool {
        self.windows.iter().any(|w| w == window)
    }

    /// Whether any predicate or the sort reads a value known only after the
    /// window-volume read.
    pub fn needs_volume(&self) -> bool {
        self.sort.field.needs_volume()
            || self.conditions.iter().any(|p| match p {
                Predicate::Compare { field, .. } => field.needs_volume(),
                Predicate::Exists {
                    field: AnyField::Numeric(f),
                    ..
                } => f.needs_volume(),
                _ => false,
            })
    }
}

/// The compiled-in presets, in their listed order. A preset that does not
/// parse is a build-breaking bug, caught by this crate's tests.
pub fn presets() -> Vec<ScanSpec> {
    PRESETS
        .iter()
        .map(|(name, json)| {
            let spec = ScanSpec::parse(json).unwrap_or_else(|e| panic!("preset {name}: {e}"));
            debug_assert_eq!(&spec.name, name);
            spec
        })
        .collect()
}

/// The preset called `name`, or `None`.
pub fn preset(name: &str) -> Option<ScanSpec> {
    presets().into_iter().find(|s| s.name == name)
}

/// What a row exposes to a spec.
pub trait ScanValues {
    fn symbol(&self) -> &str;
    fn number(&self, field: NumericField) -> Option<Decimal>;
    fn text(&self, field: TextField) -> Option<&str>;
}

/// The outcome of one spec over a set of rows.
#[derive(Debug, Clone, PartialEq)]
pub struct Evaluated<R> {
    /// The rows that matched, sorted, cut to the spec's limit.
    pub rows: Vec<R>,
    /// Rows that matched before the limit.
    pub matched: usize,
    /// Rows a predicate could not judge because the value was unknown.
    pub unmeasured: usize,
}

enum Verdict {
    Pass,
    Fail,
    Unknown,
}

fn judge<R: ScanValues>(row: &R, p: &Predicate) -> Verdict {
    match p {
        Predicate::Compare { field, op, value } => match row.number(*field) {
            None => Verdict::Unknown,
            Some(v) => {
                let ok = match op {
                    Cmp::Gte => v >= *value,
                    Cmp::Gt => v > *value,
                    Cmp::Lte => v <= *value,
                    Cmp::Lt => v < *value,
                };
                if ok {
                    Verdict::Pass
                } else {
                    Verdict::Fail
                }
            }
        },
        Predicate::In { field, values, .. } => match row.text(*field) {
            None => Verdict::Unknown,
            Some(t) if values.iter().any(|v| v == t) => Verdict::Pass,
            Some(_) => Verdict::Fail,
        },
        Predicate::Exists { field, .. } => {
            let present = match field {
                AnyField::Numeric(f) => row.number(*f).is_some(),
                AnyField::Text(f) => row.text(*f).is_some(),
            };
            if present {
                Verdict::Pass
            } else {
                Verdict::Fail
            }
        }
    }
}

/// Evaluate `spec` over `rows`. A row fails on the first predicate it fails;
/// one that fails none but cannot be judged on some is unmeasured. Sorted by
/// the spec's field (unknown last), ties broken on symbol so the same input
/// gives the same board.
pub fn evaluate<R: ScanValues + Clone>(spec: &ScanSpec, rows: &[R]) -> Evaluated<R> {
    let mut unmeasured = 0;
    let mut kept: Vec<&R> = Vec::new();
    for row in rows {
        let mut unknown = false;
        let mut failed = false;
        for p in &spec.conditions {
            match judge(row, p) {
                Verdict::Pass => {}
                Verdict::Fail => {
                    failed = true;
                    break;
                }
                Verdict::Unknown => unknown = true,
            }
        }
        if failed {
            continue;
        }
        if unknown {
            unmeasured += 1;
            continue;
        }
        kept.push(row);
    }
    let field = spec.sort.field;
    kept.sort_by(|a, b| {
        let (x, y) = (a.number(field), b.number(field));
        let by = match (x, y) {
            (Some(x), Some(y)) => match spec.sort.direction {
                Direction::Asc => x.cmp(&y),
                Direction::Desc => y.cmp(&x),
            },
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        };
        by.then_with(|| a.symbol().cmp(b.symbol()))
    });
    let matched = kept.len();
    Evaluated {
        rows: kept.into_iter().take(spec.limit).cloned().collect(),
        matched,
        unmeasured,
    }
}

/// A decimal from its string form, for rows that keep money as strings.
pub fn dec(s: &str) -> Option<Decimal> {
    Decimal::from_str(s.trim()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    #[derive(Debug, Clone, PartialEq)]
    struct Row {
        sym: &'static str,
        mv: Option<Decimal>,
        last: Decimal,
        dvol: Option<Decimal>,
        cap: Option<&'static str>,
        halt: Option<&'static str>,
    }

    impl ScanValues for Row {
        fn symbol(&self) -> &str {
            self.sym
        }
        fn number(&self, f: NumericField) -> Option<Decimal> {
            match f {
                NumericField::MovePct => self.mv,
                NumericField::AbsMovePct => self.mv.map(|m| m.abs()),
                NumericField::Last => Some(self.last),
                NumericField::DollarVol => self.dvol,
                _ => None,
            }
        }
        fn text(&self, f: TextField) -> Option<&str> {
            match f {
                TextField::CapTier => self.cap,
                TextField::HaltState => self.halt,
                TextField::Sector => None,
            }
        }
    }

    fn row(sym: &'static str, mv: &str, dvol: Option<Decimal>, cap: Option<&'static str>) -> Row {
        Row {
            sym,
            mv: dec(mv),
            last: dec!(10),
            dvol,
            cap,
            halt: None,
        }
    }

    #[test]
    fn every_preset_parses_and_is_named_for_its_file() {
        let all = presets();
        assert_eq!(all.len(), PRESETS.len());
        for (spec, (name, _)) in all.iter().zip(PRESETS) {
            assert_eq!(&spec.name, name);
        }
        assert!(preset("top-movers").is_some());
        assert!(preset("nope").is_none());
        assert!(preset("volume-surge").unwrap().needs_volume());
        assert!(!preset("big-caps-moving").unwrap().needs_volume());
    }

    #[test]
    fn an_unknown_key_or_bad_value_is_refused() {
        let good = include_str!("../../../contracts/scans/top-movers.json");
        assert!(ScanSpec::parse(good).is_ok());
        let extra = good.replacen("\"limit\": 100", "\"limit\": 100, \"colour\": \"red\"", 1);
        assert!(matches!(
            ScanSpec::parse(&extra),
            Err(ScanSpecError::Parse(_))
        ));
        let field = good.replacen("\"field\": \"last\"", "\"field\": \"float\"", 1);
        assert!(matches!(
            ScanSpec::parse(&field),
            Err(ScanSpecError::Parse(_))
        ));
        let limit = good.replacen("\"limit\": 100", "\"limit\": 301", 1);
        assert_eq!(ScanSpec::parse(&limit), Err(ScanSpecError::Limit(301)));
        let win = good.replacen("\"premarket\"", "\"overnight\"", 1);
        assert_eq!(
            ScanSpec::parse(&win),
            Err(ScanSpecError::Window("overnight".into()))
        );
        let pred = good.replacen(
            "\"op\": \"gte\", \"value\": \"1\"",
            "\"op\": \"gte\", \"value\": \"1\", \"note\": \"x\"",
            1,
        );
        assert_ne!(pred, good);
        assert!(
            ScanSpec::parse(&pred).is_err(),
            "unknown key inside a predicate"
        );
        let mixed = good.replacen(
            "\"op\": \"gte\", \"value\": \"1\"",
            "\"op\": \"in\", \"value\": \"1\"",
            1,
        );
        assert!(ScanSpec::parse(&mixed).is_err(), "`in` on a number");
        let ver = good.replacen("\"0.1\"", "\"0.2\"", 1);
        assert_eq!(
            ScanSpec::parse(&ver),
            Err(ScanSpecError::Version("0.2".into()))
        );
    }

    #[test]
    fn unknown_values_are_counted_not_passed() {
        let spec = preset("top-movers").unwrap(); // last >= 1, dollar_vol >= 100K
        let rows = vec![
            row("A", "12", Some(dec!(500000)), None),
            row("B", "-20", Some(dec!(900000)), None),
            row("C", "30", None, None),             // volume unknown
            row("D", "40", Some(dec!(5000)), None), // too little traded
        ];
        let out = evaluate(&spec, &rows);
        assert_eq!(out.matched, 2);
        assert_eq!(out.unmeasured, 1);
        let syms: Vec<&str> = out.rows.iter().map(|r| r.sym).collect();
        assert_eq!(syms, vec!["B", "A"], "by size of move either way");
    }

    #[test]
    fn a_known_failure_beats_an_unknown() {
        // D fails dollar volume outright, so it is not "unmeasured".
        let spec = preset("big-caps-moving").unwrap();
        let rows = vec![
            row("BIG", "3", None, Some("large")),
            row("SML", "9", None, Some("small")),
            row("UNK", "9", None, None),
            row("FLT", "1", None, Some("mid")),
        ];
        let out = evaluate(&spec, &rows);
        assert_eq!(
            out.rows.iter().map(|r| r.sym).collect::<Vec<_>>(),
            vec!["BIG"]
        );
        assert_eq!(out.unmeasured, 1, "UNK only");
    }

    #[test]
    fn sorting_is_deterministic_and_limited() {
        let mut spec = preset("gappers-up").unwrap(); // move >= 5, last >= 1, $vol >= 250K
        spec.limit = 2;
        let v = Some(dec!(1000000));
        let rows = vec![
            row("ZZ", "7", v, None),
            row("AA", "7", v, None),
            row("MM", "9", v, None),
        ];
        let out = evaluate(&spec, &rows);
        assert_eq!(out.matched, 3);
        assert_eq!(
            out.rows.iter().map(|r| r.sym).collect::<Vec<_>>(),
            vec!["MM", "AA"]
        );
        let again = evaluate(&spec, &rows.iter().rev().cloned().collect::<Vec<_>>());
        assert_eq!(out, again);
    }

    #[test]
    fn exists_reads_the_halt_state() {
        let spec = preset("halted").unwrap();
        let mut h = row("H", "3", None, None);
        h.halt = Some("halted");
        let n = row("N", "30", None, None);
        let out = evaluate(&spec, &[h, n]);
        assert_eq!(
            out.rows.iter().map(|r| r.sym).collect::<Vec<_>>(),
            vec!["H"]
        );
        assert_eq!(out.unmeasured, 0, "exists is a yes or no, never unknown");
    }
}
