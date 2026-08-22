//! The schedule data file (design doc Component 4): an operator-authored
//! list of briefs the scheduler runs once per tick — DATA, like prompts,
//! never a Rust literal. `context` is intentionally NOT part of this
//! shape: untrusted news/social context is out of scope for the scheduler
//! (see the slice-R design doc's "Out of scope") — every scheduled
//! `StrategyBrief` gets an empty `context`.

use std::path::Path;

use serde::Deserialize;

use crate::factory::FactoryError;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScheduledBrief {
    pub instrument_id: String,
    pub objective: String,
    /// Optional readable lineage name; omitted, one is derived from the brief.
    #[serde(default)]
    pub strategy_id: Option<String>,
    /// Refuse a spec that takes the short side, as a CHECK rather than a
    /// request.
    ///
    /// The objective text can ask for long-only and does, but asking is all it
    /// does: an objective is a prompt, and CLAUDE.md's rule about never
    /// trusting a model-stated value applies as much to a stated direction as
    /// to a stated risk/reward. This flag is read by the architect stage, which
    /// refuses a short spec and re-asks.
    ///
    /// Defaults false, so every existing brief parses unchanged.
    #[serde(default)]
    pub long_only: bool,
}

#[derive(Debug, Deserialize)]
struct ScheduleFile {
    #[serde(default)]
    briefs: Vec<ScheduledBrief>,
}

pub struct FactorySchedule;

impl FactorySchedule {
    /// Parses `path` as YAML into a `Vec<ScheduledBrief>`. A missing file
    /// or malformed YAML is a `FactoryError::Schedule`, never a panic. A
    /// file with no `briefs` key parses to an empty schedule. Warns (never
    /// fails) for any `instrument_id` absent from the instrument registry
    /// — an operator typo shouldn't crash the process, but should be loud
    /// in the logs.
    pub fn load(path: impl AsRef<Path>) -> Result<Vec<ScheduledBrief>, FactoryError> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path).map_err(|error| {
            FactoryError::Schedule(format!("reading {}: {error}", path.display()))
        })?;
        let file: ScheduleFile = serde_yaml::from_str(&text).map_err(|error| {
            FactoryError::Schedule(format!("parsing {}: {error}", path.display()))
        })?;
        warn_on_unknown_instruments(&file.briefs);
        Ok(file.briefs)
    }
}

fn warn_on_unknown_instruments(briefs: &[ScheduledBrief]) {
    match contracts::registry::Registry::load_default() {
        Ok(registry) => {
            for brief in briefs {
                if registry.get(&brief.instrument_id).is_none() {
                    tracing::warn!(
                        instrument_id = %brief.instrument_id,
                        "factory_schedule.yaml references an instrument id not in the registry"
                    );
                }
            }
        }
        Err(error) => {
            tracing::warn!(
                %error,
                "factory_schedule: could not load the instrument registry to validate instrument ids"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_yaml_path(contents: &str) -> std::path::PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "agent-runner-factory-schedule-test-{}-{n}.yaml",
            std::process::id()
        ));
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn load_parses_a_yaml_fixture_into_scheduled_briefs() {
        let path = temp_yaml_path(
            "briefs:\n  - instrument_id: BTC-USD.X\n    objective: \"mean reversion\"\n  - instrument_id: ETH-USD.X\n    objective: \"breakout\"\n",
        );

        let briefs = FactorySchedule::load(&path).unwrap();

        assert_eq!(
            briefs,
            vec![
                ScheduledBrief {
                    instrument_id: "BTC-USD.X".to_string(),
                    objective: "mean reversion".to_string(),
                    strategy_id: None,
                    long_only: false,
                },
                ScheduledBrief {
                    instrument_id: "ETH-USD.X".to_string(),
                    objective: "breakout".to_string(),
                    strategy_id: None,
                    long_only: false,
                },
            ]
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn load_returns_a_schedule_error_for_malformed_yaml() {
        let path = temp_yaml_path("briefs: [this is not valid: - yaml structure");

        let err = FactorySchedule::load(&path).unwrap_err();

        assert!(matches!(err, FactoryError::Schedule(_)));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn load_returns_a_schedule_error_for_a_missing_file() {
        let err = FactorySchedule::load("/nonexistent/path/does-not-exist.yaml").unwrap_err();
        assert!(matches!(err, FactoryError::Schedule(_)));
    }

    #[test]
    fn load_returns_an_empty_schedule_for_a_file_with_no_briefs_key() {
        // An operator scaffold with nothing configured yet — an empty YAML
        // mapping, not an error.
        let path = temp_yaml_path("{}\n");

        let briefs = FactorySchedule::load(&path).unwrap();

        assert_eq!(briefs, vec![]);
        std::fs::remove_file(&path).ok();
    }
}
