//! Parameter shapes for the research read tools (`crate::research`).
use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct LimitParams {
    /// How many rows at most. core-api caps it.
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct ListIdeasParams {
    /// Only ideas in this status; an unknown one is refused with a 400.
    pub status: Option<String>,
    /// How many ideas at most (default 20). core-api caps it.
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct GetIdeaParams {
    /// The idea's id, as list_ideas gives it.
    pub id: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct ListEventsParams {
    /// Only this symbol, e.g. "NVDA".
    pub symbol: Option<String>,
    /// Only events that were sent as notifications.
    pub notified_only: Option<bool>,
    /// How many events at most (default 20). core-api caps it.
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct ListNewsParams {
    /// Only this symbol, e.g. "NVDA".
    pub symbol: Option<String>,
    /// How many items at most (default 20). core-api caps it.
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct ListRecommendationsParams {
    /// "rules" or "sweep".
    pub source: Option<String>,
    /// How many recommendations at most (default 20). core-api caps it.
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct ListFactoryRunsParams {
    /// Only this strategy's runs.
    pub strategy_id: Option<String>,
    /// How many runs at most (default 20). core-api caps it.
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema, Default)]
pub struct SymbolParams {
    /// One symbol, e.g. "NVDA".
    pub symbol: Option<String>,
}

/// The scanner's market windows, as core-api's route names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ScanWindow {
    Premarket,
    Regular,
    Afterhours,
}

impl ScanWindow {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Premarket => "premarket",
            Self::Regular => "regular",
            Self::Afterhours => "afterhours",
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct GetScanParams {
    pub window: ScanWindow,
    /// A scan's name from list_scans; leave out for the window's main board.
    pub scan: Option<String>,
}

/// core-api's idea id: `idea_` and 32 lowercase hex digits. Checked here
/// because it is spliced into a URL path.
pub fn is_idea_id(s: &str) -> bool {
    s.strip_prefix("idea_")
        .is_some_and(|h| h.len() == 32 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_idea_id_reaches_a_path() {
        assert!(is_idea_id(&format!("idea_{}", "0a".repeat(16))));
        for bad in ["", "idea_", "idea_../../admin", "runs", "budget"] {
            assert!(!is_idea_id(bad), "{bad:?}");
        }
        assert!(!is_idea_id(&format!("idea_{}", "0A".repeat(16))));
    }
}
