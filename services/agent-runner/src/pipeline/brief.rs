//! The pipeline's input: what to design a strategy for, plus any untrusted
//! context that must be neutralized (via `guardrail::neutralize`) before a
//! model ever sees it. `SourceLabel` is an allow-listed enum — the ONLY
//! values `neutralize`'s `source_label` may take — never free-form,
//! caller-derived text (slice-O follow-up: bounds the cost-metering metric
//! label cardinality and the untrusted-data fence marker).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceLabel {
    NewsFeed,
    SocialPost,
    AnalystNote,
}

impl SourceLabel {
    pub fn tag(self) -> &'static str {
        match self {
            SourceLabel::NewsFeed => "news-feed",
            SourceLabel::SocialPost => "social-post",
            SourceLabel::AnalystNote => "analyst-note",
        }
    }
}

/// An untrusted snippet of external text plus its allow-listed provenance.
/// `text` must never be spliced into a prompt directly — only the
/// `guardrail::neutralize` paraphrase of it may reach a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalSnippet {
    pub label: SourceLabel,
    pub text: String,
}

/// What to design a strategy for. `objective` is operator-authored and
/// trusted (goes into a prompt directly); `context` is untrusted and must be
/// neutralized per-snippet before use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyBrief {
    pub instrument_id: String,
    pub objective: String,
    /// Operator-chosen registry lineage. `None` derives one from the brief —
    /// see `pipeline::lineage`. Never model-chosen: the id is the registry key
    /// and must be stable across runs for versions to accumulate.
    pub strategy_id: Option<String>,
    pub context: Vec<ExternalSnippet>,
    /// Refuse a short-side spec for this brief. Enforced in the architect
    /// stage, not merely asked for in the objective — see
    /// `factory::brief_schedule::ScheduledBrief::long_only`.
    pub long_only: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_label_tag_returns_the_fixed_lower_kebab_tags() {
        assert_eq!(SourceLabel::NewsFeed.tag(), "news-feed");
        assert_eq!(SourceLabel::SocialPost.tag(), "social-post");
        assert_eq!(SourceLabel::AnalystNote.tag(), "analyst-note");
    }

    #[test]
    fn strategy_brief_holds_trusted_objective_and_untrusted_context_separately() {
        let brief = StrategyBrief {
            instrument_id: "BTC-USD.X".to_string(),
            objective: "mean reversion on hourly bars".to_string(),
            strategy_id: None,
            long_only: false,
            context: vec![ExternalSnippet {
                label: SourceLabel::NewsFeed,
                text: "some headline".to_string(),
            }],
        };
        assert_eq!(brief.context.len(), 1);
        assert_eq!(brief.context[0].label, SourceLabel::NewsFeed);
    }
}
