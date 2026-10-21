//! F-44: what the research manager read on a stored run, rebuilt so a
//! candidate prompt can be judged on the same inputs (`src/bin/idea_replay.rs`).
//!
//! A run's transcript keeps each role's OUTPUT, never its prompt
//! (`run_record`), but steps 3 to 5 read nothing else: the brief's header
//! (from the stored context) plus the analysts' and the debate's outputs,
//! assembled exactly as [`committee::run`](super::committee::run) assembles
//! them. The rebuild is exact unless an output was cut to
//! [`TRANSCRIPT_CHARS`](super::committee::TRANSCRIPT_CHARS) (`truncated`),
//! and every such run says so.
//!
//! Dry run only: nothing here writes, claims or reports.

use serde::Deserialize;

use super::brief;
use super::client::Claimed;
use super::committee::{roles, section, DecisionInputs, CUT_MARKER};
use crate::lenient::parse_lenient;

/// One turn as `idea_runs.transcript` stores it. Every field after `role`
/// and `output` is optional on older runs (`run_record::Turn`).
#[derive(Debug, Clone, Deserialize)]
pub struct StoredTurn {
    pub role: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub cut_at_token_limit: bool,
}

impl StoredTurn {
    /// The text the next role was given: the output, with the cut marker
    /// when the model stopped at its token limit (`committee` `Ctx::call`).
    fn passed_on(&self) -> String {
        if self.cut_at_token_limit {
            format!("{}\n{CUT_MARKER}", self.output)
        } else {
            self.output.clone()
        }
    }
}

/// Where a run's macro note came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MacroSource {
    /// This run called the macro analyst itself.
    Own,
    /// The worker reused the session's note, written by an earlier run of
    /// the same session (no macro turn in this run).
    Session,
    /// No macro turn for the session anywhere: the run had no snapshot.
    None,
}

/// A run's decision inputs, and how far they can be trusted.
#[derive(Debug, Clone)]
pub struct Rebuilt {
    pub inputs: DecisionInputs,
    /// False when an output the manager read was cut to the transcript
    /// limit: the rebuilt text is then a prefix of what the model saw.
    pub exact: bool,
    pub macro_source: MacroSource,
    /// The stored research manager's raw reply, for old-vs-new.
    pub old_manager: Option<String>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RebuildError {
    #[error("the transcript has no {0} turn")]
    Missing(&'static str),
}

/// Rebuild steps 3 to 5's inputs from one run's transcript. `session_macro`
/// is the macro turn an earlier run of the same session wrote, used when
/// this run has none (the worker's per-session cache).
pub fn rebuild(
    claimed: &Claimed,
    turns: &[StoredTurn],
    session_macro: Option<&StoredTurn>,
) -> Result<Rebuilt, RebuildError> {
    let find = |role: &str| turns.iter().find(|t| t.role == role);
    let required = |role: &'static str| find(role).ok_or(RebuildError::Missing(role));

    let technical = required(roles::TECHNICAL)?;
    let fundamentals = required(roles::FUNDAMENTALS)?;
    let bull = required(roles::BULL)?;
    let bear = required(roles::BEAR)?;
    let news = find(roles::NEWS);
    let (macro_turn, macro_source) = match (find(roles::MACRO), session_macro) {
        (Some(t), _) => (Some(t), MacroSource::Own),
        (None, Some(t)) => (Some(t), MacroSource::Session),
        (None, None) => (None, MacroSource::None),
    };

    let news_text = news.map_or_else(
        || "No recent news was available for this symbol.".to_string(),
        StoredTurn::passed_on,
    );
    let macro_text = macro_turn.map_or_else(
        || "No macro snapshot for this session.".to_string(),
        StoredTurn::passed_on,
    );
    let reports = [
        section("Technical analyst", &technical.passed_on()),
        section("News analyst", &news_text),
        section("Fundamentals analyst", &fundamentals.passed_on()),
        section("Macro", &macro_text),
    ]
    .concat();
    let debate = [
        section("Bull case", &bull.passed_on()),
        section("Bear case", &bear.passed_on()),
    ]
    .concat();

    let read = [
        Some(technical),
        Some(fundamentals),
        Some(bull),
        Some(bear),
        news,
        macro_turn,
    ];
    let exact = read.iter().flatten().all(|t| !t.truncated);

    Ok(Rebuilt {
        inputs: DecisionInputs {
            header: brief::header(claimed),
            reports,
            debate,
            technical: technical.passed_on(),
        },
        exact,
        macro_source,
        old_manager: find(roles::MANAGER).map(|t| t.output.clone()),
    })
}

/// The decision a research manager's reply names (`long`, `short`,
/// `no_trade`), or `None` when it does not parse as one, read the way
/// `committee` reads it.
pub fn manager_decision(raw: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Decision {
        decision: String,
    }
    parse_lenient::<Decision>(raw).ok().map(|d| d.decision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn claimed() -> Claimed {
        serde_json::from_value(json!({
            "run_id": 1,
            "idea": {"id": "idea_x", "symbol": "NVDA", "origin": "scan", "direction_hint": null},
            "context": {"context_id": 2, "as_of_session": "2026-10-01", "reference_px": "231.49",
                        "shortable": true, "atr14": "5.82", "earnings_in_days": null,
                        "payload": {}},
            "macro": null
        }))
        .unwrap()
    }

    fn turn(role: &str, output: &str) -> StoredTurn {
        StoredTurn {
            role: role.into(),
            output: output.into(),
            truncated: false,
            cut_at_token_limit: false,
        }
    }

    fn base() -> Vec<StoredTurn> {
        vec![
            turn(roles::TECHNICAL, "tech"),
            turn(roles::FUNDAMENTALS, "fund"),
            turn(roles::BULL, "bull"),
            turn(roles::BEAR, "bear"),
            turn(roles::MANAGER, r#"{"decision": "no_trade", "thesis": "x"}"#),
        ]
    }

    #[test]
    fn a_missing_analyst_is_refused_not_guessed() {
        let turns: Vec<_> = base()
            .into_iter()
            .filter(|t| t.role != roles::FUNDAMENTALS)
            .collect();
        assert_eq!(
            rebuild(&claimed(), &turns, None).unwrap_err(),
            RebuildError::Missing(roles::FUNDAMENTALS)
        );
    }

    #[test]
    fn no_news_and_no_macro_read_as_the_committee_writes_them() {
        let r = rebuild(&claimed(), &base(), None).unwrap();
        assert!(r
            .inputs
            .reports
            .contains("\n## News analyst\nNo recent news was available for this symbol.\n"));
        assert!(r
            .inputs
            .reports
            .contains("\n## Macro\nNo macro snapshot for this session.\n"));
        assert_eq!(r.macro_source, MacroSource::None);
        assert!(r.exact);
    }

    #[test]
    fn the_sessions_macro_note_fills_a_run_that_reused_it() {
        let note = turn(roles::MACRO, "Rates high.");
        let r = rebuild(&claimed(), &base(), Some(&note)).unwrap();
        assert!(r.inputs.reports.ends_with("\n## Macro\nRates high.\n"));
        assert_eq!(r.macro_source, MacroSource::Session);
        // The run's own note wins over the session's.
        let mut own = base();
        own.push(turn(roles::MACRO, "Own note."));
        let r = rebuild(&claimed(), &own, Some(&note)).unwrap();
        assert!(r.inputs.reports.ends_with("\n## Macro\nOwn note.\n"));
        assert_eq!(r.macro_source, MacroSource::Own);
    }

    #[test]
    fn a_cut_short_answer_carries_its_marker_and_a_truncated_one_is_inexact() {
        let mut turns = base();
        turns[2].cut_at_token_limit = true;
        let r = rebuild(&claimed(), &turns, None).unwrap();
        assert!(r
            .inputs
            .debate
            .starts_with(&format!("\n## Bull case\nbull\n{CUT_MARKER}\n")));
        assert!(r.exact, "a cut answer is still stored whole");
        turns[3].truncated = true;
        assert!(!rebuild(&claimed(), &turns, None).unwrap().exact);
    }

    #[test]
    fn the_old_decision_is_read_as_the_committee_reads_it() {
        assert_eq!(
            manager_decision("```json\n{\"decision\": \"no_trade\", \"thesis\": \"t\"}\n```")
                .as_deref(),
            Some("no_trade")
        );
        assert_eq!(manager_decision("not json"), None);
    }
}
