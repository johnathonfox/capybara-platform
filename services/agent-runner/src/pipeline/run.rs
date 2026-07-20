//! The orchestrator (design doc Component `run.rs`): neutralize untrusted
//! context -> analyst -> debate -> architect -> risk-critic, looping the
//! architect<->risk-critic revise cycle up to `PipelineConfig::max_revisions`
//! times, then running the DETERMINISTIC promotion gate inline. A gate
//! `Fail` rides inside the returned `Candidate` — it is never a
//! `PipelineError` (cardinal rule #1: LLMs propose, deterministic systems
//! decide).

use llm::{Provider, Router, Sleeper, Tier};
use promotion::check::{check, GateConfig, GateReport};
use promotion::claims::StatedMetrics;
use promotion::geometry::recompute;

use contracts::spec::AnySpec;

use crate::guardrail::{default_max_input_chars, neutralize};
use crate::pipeline::brief::StrategyBrief;
use crate::pipeline::error::PipelineError;
use crate::pipeline::stages::analyst::{run_analyst, AnalystFinding};
use crate::pipeline::stages::architect::{run_architect, ArchitectOutput};
use crate::pipeline::stages::debate::{run_debate, DebateOutcome};
use crate::pipeline::stages::risk_critic::{run_risk_critic, CritiqueVerdict};
use crate::pipeline::transcript::{Transcript, TranscriptEntry};
use crate::prompts::PromptStore;

#[derive(Debug, Clone, PartialEq)]
pub struct PipelineConfig {
    pub max_revisions: u8,
    pub max_input_chars: usize,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            max_revisions: 1,
            max_input_chars: default_max_input_chars(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub spec: AnySpec,
    pub claims: StatedMetrics,
    pub gate: GateReport,
    pub transcript: Transcript,
}

fn architect_label(round: u8) -> String {
    if round == 0 {
        "architect".to_string()
    } else {
        format!("architect:revision:{round}")
    }
}

fn risk_critic_label(round: u8) -> String {
    if round == 0 {
        "risk_critic".to_string()
    } else {
        format!("risk_critic:revision:{round}")
    }
}

pub async fn run_pipeline<P: Provider, S: Sleeper>(
    router: &Router<P, S>,
    prompts: &PromptStore,
    brief: &StrategyBrief,
    config: &PipelineConfig,
) -> Result<Candidate, PipelineError> {
    let mut transcript = Transcript::new();

    let mut neutralized_context = Vec::with_capacity(brief.context.len());
    for snippet in &brief.context {
        let paraphrase = neutralize(
            router,
            prompts,
            &snippet.text,
            snippet.label.tag(),
            config.max_input_chars,
        )
        .await?;
        neutralized_context.push(paraphrase);
    }

    let finding: AnalystFinding =
        run_analyst(router, prompts, &brief.objective, &neutralized_context).await?;
    transcript.push(TranscriptEntry {
        label: "analyst".to_string(),
        tier: Tier::Cheap,
        output: format!("{finding:?}"),
    });

    let debate_outcome: DebateOutcome =
        run_debate(router, prompts, &brief.objective, &finding).await?;
    transcript.push(TranscriptEntry {
        label: "debate".to_string(),
        tier: Tier::Cheap,
        output: format!("{debate_outcome:?}"),
    });

    let mut round: u8 = 0;
    let mut architect_output: ArchitectOutput = run_architect(
        router,
        prompts,
        &brief.objective,
        &finding,
        &debate_outcome,
        None,
        &architect_label(round),
    )
    .await?;
    transcript.push(TranscriptEntry {
        label: architect_label(round),
        tier: Tier::Frontier,
        output: format!("{architect_output:?}"),
    });

    loop {
        let verdict = run_risk_critic(
            router,
            prompts,
            &architect_output,
            &risk_critic_label(round),
        )
        .await?;
        transcript.push(TranscriptEntry {
            label: risk_critic_label(round),
            tier: Tier::Frontier,
            output: format!("{verdict:?}"),
        });

        match verdict {
            CritiqueVerdict::Approve => break,
            CritiqueVerdict::Revise { reasons } => {
                if round >= config.max_revisions {
                    break;
                }
                round += 1;
                architect_output = run_architect(
                    router,
                    prompts,
                    &brief.objective,
                    &finding,
                    &debate_outcome,
                    Some(&reasons),
                    &architect_label(round),
                )
                .await?;
                transcript.push(TranscriptEntry {
                    label: architect_label(round),
                    tier: Tier::Frontier,
                    output: format!("{architect_output:?}"),
                });
            }
        }
    }

    let recomputed = recompute(&architect_output.spec);
    let gate = check(
        recomputed,
        Some(architect_output.claims),
        &GateConfig::default(),
    );

    Ok(Candidate {
        spec: architect_output.spec,
        claims: architect_output.claims,
        gate,
        transcript,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm::{MockProvider, NoopSleeper, RouterConfig, TierPrice};
    use promotion::check::Verdict;
    use rust_decimal::Decimal;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const SPEC_JSON: &str = r#"{
  "spec_version": "0.1",
  "id": "btc-reversion-v1",
  "universe": { "asset_class": "crypto", "symbols": ["BTC-USD.X"] },
  "data": ["bars_1m"],
  "signals": [{ "id": "dip", "type": "zscore_reversion", "lookback_bars": 120, "entry_z": 2.0 }],
  "entry": { "rule": "all_signals", "order_type": "market" },
  "exit": { "stop_loss_pct": 3, "take_profit_pct": 6 },
  "sizing": { "method": "vol_target", "annual_vol_target_pct": 15, "max_position_pct": 10 },
  "risk": { "max_positions": 2, "max_gross_exposure": 0.5, "daily_loss_kill_pct": 2, "max_drawdown_kill_pct": 8 },
  "schedule": { "evaluate": "on_bar_close", "timeframe": "1h" }
}"#;

    static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_prompts_dir_all_roles() -> PathBuf {
        let n = DIR_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "agent-runner-run-pipeline-test-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        for (name, content) in [
            ("analyst", "You are the analyst."),
            ("debate_bull", "Argue the bull case."),
            ("debate_bear", "Argue the bear case."),
            ("debate_judge", "Synthesize a verdict."),
            ("architect", "You are the architect."),
            ("risk_critic", "You are the risk critic."),
            ("guardrail_paraphrase", "You are a neutral paraphraser."),
        ] {
            std::fs::write(dir.join(format!("{name}.md")), content).unwrap();
        }
        dir
    }

    fn test_router_config() -> RouterConfig {
        RouterConfig {
            token_floor_frontier: 1024,
            token_floor_cheap: 256,
            max_retries: 3,
            retry_backoff_ms: 0,
            cot_start: "<think>".to_string(),
            cot_end: "</think>".to_string(),
            price_frontier: TierPrice {
                input_per_1k: Decimal::ZERO,
                output_per_1k: Decimal::ZERO,
            },
            price_cheap: TierPrice {
                input_per_1k: Decimal::ZERO,
                output_per_1k: Decimal::ZERO,
            },
        }
    }

    fn happy_path_provider() -> MockProvider {
        let envelope =
            format!(r#"{{"spec": {SPEC_JSON}, "stated_metrics": {{"risk_reward": "2.0"}}}}"#);
        MockProvider::default()
            .with_fixture(
                "analyst",
                Tier::Cheap,
                r#"{"thesis": "oversold bounce", "key_levels": ["61500"], "confidence": 0.7}"#,
            )
            .with_fixture(
                "debate_bull",
                Tier::Cheap,
                r#"{"argument": "oversold, expect a bounce"}"#,
            )
            .with_fixture(
                "debate_bear",
                Tier::Cheap,
                r#"{"argument": "funding still crowded short"}"#,
            )
            .with_fixture(
                "debate_judge",
                Tier::Cheap,
                r#"{"synthesis": "modest long bias, tight risk"}"#,
            )
            .with_fixture("architect", Tier::Frontier, envelope)
            .with_fixture("risk_critic", Tier::Frontier, r#"{"verdict": "approve"}"#)
    }

    fn brief_with_no_context() -> StrategyBrief {
        StrategyBrief {
            instrument_id: "BTC-USD.X".to_string(),
            objective: "mean reversion on BTC".to_string(),
            context: vec![],
        }
    }

    #[tokio::test]
    async fn run_pipeline_wires_every_stage_and_returns_a_gated_pass_candidate() {
        let dir = temp_prompts_dir_all_roles();
        let prompts = PromptStore::load(&dir);
        let router = Router::new(happy_path_provider(), test_router_config(), NoopSleeper);

        let candidate = run_pipeline(
            &router,
            &prompts,
            &brief_with_no_context(),
            &PipelineConfig::default(),
        )
        .await
        .unwrap();

        assert_eq!(candidate.gate.verdict, Verdict::Pass);
        assert!(matches!(candidate.spec, AnySpec::V1(_)));
        assert_eq!(candidate.transcript.entries().len(), 4); // analyst, debate, architect, risk_critic
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_pipeline_propagates_missing_prompt_when_a_stage_prompt_is_absent() {
        let n = DIR_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "agent-runner-run-pipeline-missing-prompt-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap(); // no prompt files at all
        let prompts = PromptStore::load(&dir);
        let router = Router::new(MockProvider::default(), test_router_config(), NoopSleeper);

        let err = run_pipeline(
            &router,
            &prompts,
            &brief_with_no_context(),
            &PipelineConfig::default(),
        )
        .await
        .unwrap_err();

        assert!(matches!(err, PipelineError::MissingPrompt(role) if role == "analyst"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
