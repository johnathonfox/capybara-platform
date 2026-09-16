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

impl StrategyBrief {
    /// Whether a short-side spec must be refused for this brief: the operator
    /// said so (`long_only`), or the instrument cannot be shorted at all.
    ///
    /// The second half is derived from the instrument registry, not configured
    /// (#101). Alpaca does not short crypto (every crypto pair is
    /// `shortable: false`), but only a brief that remembered `long_only` was
    /// protected. The scheduled BTC and ETH briefs did not set it, and nothing
    /// downstream checks shortability: the backtester and the promotion gate
    /// would approve a short crypto spec, and then the pre-trade gate would
    /// refuse every live entry.
    ///
    /// Equity shortability is per asset and can change at the broker, so it
    /// is not derived here; an equity that cannot be shorted (SOXL) still sets
    /// `long_only`. An instrument missing from the registry derives nothing
    /// (`factory_schedule.yaml` already warns about those at load).
    pub fn refuses_short(&self) -> bool {
        self.long_only || instrument_is_crypto(&self.instrument_id)
    }
}

fn instrument_is_crypto(instrument_id: &str) -> bool {
    use contracts::registry::{AssetClass, Registry};
    static REGISTRY: std::sync::OnceLock<Option<Registry>> = std::sync::OnceLock::new();
    REGISTRY
        .get_or_init(|| Registry::load_default().ok())
        .as_ref()
        .and_then(|r| r.get(instrument_id))
        .is_some_and(|i| i.asset_class == AssetClass::Crypto)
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

    fn brief_on(instrument_id: &str, long_only: bool) -> StrategyBrief {
        StrategyBrief {
            instrument_id: instrument_id.to_string(),
            objective: "anything".to_string(),
            strategy_id: None,
            context: vec![],
            long_only,
        }
    }

    #[test]
    fn crypto_refuses_short_from_the_registry_and_equities_only_by_flag() {
        assert!(brief_on("BTC-USD.X", false).refuses_short());
        assert!(brief_on("ETH-USD.X", false).refuses_short());
        assert!(!brief_on("SOXS.US", false).refuses_short());
        assert!(brief_on("SOXL.US", true).refuses_short());
        assert!(!brief_on("NOT-IN-REGISTRY.US", false).refuses_short());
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
