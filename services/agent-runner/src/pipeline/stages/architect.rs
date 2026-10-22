//! The architect stage (Frontier tier, ADR-14): authors a candidate
//! strategy spec + a stated-metrics sidecar claim. The model returns one
//! JSON envelope `{"spec": {...}, "stated_metrics": {...}}`; `spec` is
//! extracted and parsed STRICTLY via `contracts::spec::parse_any` (ADR-15 —
//! the final spec never tolerates unknown keys), `stated_metrics` is
//! extracted and parsed leniently. A spec that fails strict parsing gets
//! exactly one bounded re-ask before `PipelineError::InvalidSpec`.

use rust_decimal::Decimal;

use contracts::spec::{parse_any, AnySpec, SpecError, SpecSide, Universe};
use llm::{CompletionRequest, Message, Provider, Role, Router, Sleeper, Tier};
use promotion::claims::StatedMetrics;

use crate::lenient;
use crate::pipeline::error::PipelineError;
use crate::pipeline::roles;
use crate::pipeline::stages::analyst::AnalystFinding;
use crate::pipeline::stages::debate::DebateOutcome;
use crate::prompts::PromptStore;

#[derive(Debug, Clone, PartialEq)]
pub struct ArchitectOutput {
    pub spec: AnySpec,
    pub claims: StatedMetrics,
}

/// The corrective hint prefixed to a re-ask, carrying the REAL error. Appended
/// to the re-ask prompt ONLY — the first attempt never carries it.
///
/// It used to say only "your previous response was not valid JSON", discarding
/// the parse/validation error entirely — which repaired nothing whenever the
/// response was already valid JSON and merely violated the schema. Live on
/// 2026-08-12 the architect returned ids with hyphens (against
/// `^[a-z0-9_]{1,32}$`) and a negative `entry_z` (against `minimum: 0.5`); both
/// were re-asked blind, both failed identically the second time, and both
/// briefs were lost for the cycle. The strict spec is deliberately unforgiving
/// (CLAUDE.md: validate, reject, retry) — so the retry has to be told what to
/// fix.
fn reask_hint(error: &str) -> String {
    format!(
        "Your previous response was rejected: {error}\n\n\
         Fix exactly that problem and return one JSON object and nothing else. \
         Every field must satisfy the strategy spec schema.",
    )
}

/// Builds the architect's user turn.
///
/// `instrument_id` leads, and it is not decoration. The brief carries the
/// instrument, but for a long time this function did not take it: the architect
/// saw an objective ("mean-reversion on the 1h timeframe, tight risk") and two
/// upstream summaries, and had to infer what it was trading from whatever the
/// analyst happened to mention. It inferred badly and consistently. Live on
/// 2026-08-13 a BTC-USD.X brief produced `eurusd-1h-mean-reversion-tight-risk`
/// for 23 consecutive versions — an FX name on a crypto spec, because that
/// objective reads like an FX brief — while the ETH-USD.X brief filed itself as
/// `btc-trend-breakout-conservative`. Both had the right `universe.symbols`,
/// which is what makes this so easy to miss: the specs traded the correct
/// instrument under a name that said otherwise, and a registry indexed by id
/// stops being readable.
///
/// Telling the prompt to "name what you are actually trading" cannot fix that,
/// because nothing in the request said what that was. So the instrument is
/// stated here, once, as the first line the model reads.
fn build_architect_prompt(
    instrument_id: &str,
    objective: &str,
    analyst: &AnalystFinding,
    debate: &DebateOutcome,
    prior_reasons: Option<&[String]>,
) -> String {
    let mut prompt = format!(
        "Instrument: {instrument_id}\n\
         Objective: {objective}\nAnalyst thesis: {}\nDebate synthesis: {}\n",
        analyst.thesis, debate.synthesis
    );
    if let Some(reasons) = prior_reasons {
        // Two different kinds of thing arrive here and the model should not
        // confuse them: the risk critic's opinion of THIS draft, and the
        // promotion gate's measured verdict on the PREVIOUS version of this
        // lineage (those lines self-identify as `vN was rejected ...`). The
        // second is evidence from a real backtest, not an opinion, and it is
        // the only memory the factory has — every cycle authors a fresh spec.
        prompt.push_str(
            "Problems to address. A line beginning `vN was rejected` is the promotion \
             gate's MEASURED verdict on the previous version of this strategy — a real \
             backtest over a year of bars with fees and slippage, not an opinion. Do not \
             repeat what it rejected:\n",
        );
        for reason in reasons {
            prompt.push_str("- ");
            prompt.push_str(reason);
            prompt.push('\n');
        }
    }
    prompt.push_str(
        "Respond with one JSON object: {\"spec\": <strategy spec>, \"stated_metrics\": {...}}.",
    );
    prompt
}

/// The spec must trade exactly the briefed instrument (#100).
///
/// The instrument is stated in the prompt, but a prompt is a request, not a
/// guarantee. A SOXS brief that came back as a SOXL spec used to be accepted:
/// filed under the SOXS lineage, backtested here over SOXS bars (stored as
/// `claimed_backtest`), re-run by core-api over SOXL bars, and the lineage's
/// rejection reasons then described an instrument the brief is not about. A
/// wider universe is refused for the same reason, and the factory backtester
/// cannot run one anyway.
fn check_universe(spec: &AnySpec, instrument_id: &str) -> Result<(), PipelineError> {
    let got = match spec.universe() {
        Universe::Static(u) if u.symbols.len() == 1 && u.symbols[0] == instrument_id => {
            return Ok(())
        }
        Universe::Static(u) => format!("{:?}", u.symbols),
        Universe::Screen(_) => "a screen universe".to_string(),
    };
    let reason = format!(
        "this brief is for {instrument_id}: \"universe\" must be static with \
         \"symbols\": [\"{instrument_id}\"], got {got}"
    );
    Err(PipelineError::InvalidSpec(SpecError::Schema(vec![reason])))
}

fn parse_architect_envelope(
    text: &str,
    instrument_id: &str,
    long_only: bool,
) -> Result<ArchitectOutput, PipelineError> {
    // The OUTER envelope is an intermediate wrapper — a frontier model may
    // fence it or add a preamble (as the cheap stages do). Strip that before
    // parsing; the INNER `spec` is still validated STRICTLY via `parse_any`.
    let text = crate::lenient::extract_json(text);
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| PipelineError::InvalidSpec(SpecError::Json(e)))?;

    let spec_value = value.get("spec").cloned().ok_or_else(|| {
        PipelineError::InvalidSpec(SpecError::Schema(vec![
            "architect response missing 'spec' key".to_string(),
        ]))
    })?;
    let spec_json = serde_json::to_string(&spec_value)
        .map_err(|e| PipelineError::InvalidSpec(SpecError::Json(e)))?;
    let spec = parse_any(&spec_json).map_err(PipelineError::InvalidSpec)?;
    check_universe(&spec, instrument_id)?;

    // Raised HERE, inside the parse, so the bounded re-ask above picks it up
    // and hands the model the real reason — the same repair path a malformed
    // spec gets, rather than a second mechanism that fails differently.
    //
    // The objective asks for long-only too. This is what makes it true: an
    // objective is a prompt, and a model that ignores one sentence in a long
    // brief is ordinary, not exceptional. On a non-shortable instrument the
    // divergence is the point — a short spec backtests fine (the backtester
    // knows nothing of shortability) and is then refused at submit by the
    // pre-trade gate, so it would pass promotion and never place a trade.
    if long_only && spec.side() == SpecSide::Short {
        return Err(PipelineError::InvalidSpec(SpecError::Schema(vec![
            "this brief is long-only: \"side\": \"short\" is not permitted, \
             the instrument cannot be sold short at the broker"
                .to_string(),
        ])));
    }

    let claims_value = value
        .get("stated_metrics")
        .cloned()
        .filter(|v| !v.is_null())
        .unwrap_or_else(|| serde_json::Value::Object(Default::default()));
    let claims: StatedMetrics = lenient::parse_lenient(&claims_value.to_string())
        .map_err(|e| PipelineError::LenientParse(e.to_string()))?;

    Ok(ArchitectOutput { spec, claims })
}

#[allow(clippy::too_many_arguments)]
pub async fn run_architect<P: Provider, S: Sleeper>(
    router: &Router<P, S>,
    prompts: &PromptStore,
    instrument_id: &str,
    objective: &str,
    analyst: &AnalystFinding,
    debate: &DebateOutcome,
    prior_reasons: Option<&[String]>,
    long_only: bool,
    label: &str,
) -> Result<ArchitectOutput, PipelineError> {
    let system = prompts
        .get(roles::ARCHITECT)
        .ok_or_else(|| PipelineError::MissingPrompt(roles::ARCHITECT.to_string()))?;
    let user_content =
        build_architect_prompt(instrument_id, objective, analyst, debate, prior_reasons);

    let request = CompletionRequest {
        tier: Tier::Frontier,
        system: system.clone(),
        messages: vec![Message {
            cache: false,
            role: Role::User,
            content: user_content.clone(),
        }],
        max_tokens: 2048,
        temperature: Decimal::ZERO,
        label: label.to_string(),
    };
    let response = router.complete(request).await?;

    match parse_architect_envelope(&response.text, instrument_id, long_only) {
        Ok(output) => Ok(output),
        Err(first_attempt_error) => {
            // A real repair turn: the original request, WHAT THE MODEL
            // ACTUALLY REPLIED, then the correction. The re-ask used to be a
            // single user message — hint plus the original brief — so the model
            // was told "your previous response was rejected: `4h` is not one of
            // [...]" while never being shown the response in question. It had
            // to regenerate from scratch, and a brief that says "hold hours not
            // days" pulls it straight back to `4h`. The correction had nothing
            // to attach to.
            //
            // Observed 2026-08-18: ETH re-emitted `"timeframe": "4h"` and SOXS
            // re-emitted an extra property, both after a re-ask whose hint
            // already named the exact violation. Two of six briefs lost that
            // cycle.
            let reask_request = CompletionRequest {
                tier: Tier::Frontier,
                system,
                messages: vec![
                    Message {
                        cache: false,
                        role: Role::User,
                        content: user_content.clone(),
                    },
                    Message {
                        cache: false,
                        role: Role::Assistant,
                        content: response.text.clone(),
                    },
                    Message {
                        cache: false,
                        role: Role::User,
                        content: reask_hint(&first_attempt_error.to_string()),
                    },
                ],
                max_tokens: 2048,
                temperature: Decimal::ZERO,
                label: format!("{label}:reask"),
            };
            let reask_response = router.complete(reask_request).await?;
            parse_architect_envelope(&reask_response.text, instrument_id, long_only)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm::{
        CompletionResponse, LlmError, MockProvider, ModelId, NoopSleeper, RouterConfig, TierPrice,
        Usage,
    };
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    const SPEC_JSON: &str = r#"{
  "spec_version": "0.1",
  "id": "btc-reversion-v1",
  "name": "BTC mean reversion, hourly",
  "notes": "Hand-written phase-3 fixture. Enters oversold z-score dips on the consolidated mid, guarded by venue-deviation and standard kill switches.",
  "universe": {
    "asset_class": "crypto",
    "symbols": ["BTC-USD.X"]
  },
  "data": ["bars_1m", "crypto_mid", "funding_rates"],
  "signals": [
    { "id": "dip", "type": "zscore_reversion", "lookback_bars": 120, "entry_z": 2.0, "exit_z": 0.5 },
    { "id": "not_crowded", "type": "funding_rate_extreme", "threshold_bps": 15, "direction": "short_crowded" }
  ],
  "entry": { "rule": "all_signals", "order_type": "limit", "limit_offset_bps": 5 },
  "exit": { "stop_loss_pct": 3, "take_profit_pct": 6, "time_stop_bars": 720 },
  "sizing": { "method": "vol_target", "annual_vol_target_pct": 15, "max_position_pct": 10 },
  "risk": {
    "max_positions": 2,
    "max_gross_exposure": 0.5,
    "daily_loss_kill_pct": 2,
    "max_drawdown_kill_pct": 8,
    "venue_deviation_max_bps": 25
  },
  "schedule": { "evaluate": "on_bar_close", "timeframe": "1h" }
}"#;

    static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_prompts_dir(files: &[(&str, &str)]) -> PathBuf {
        let n = DIR_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "agent-runner-architect-test-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        for (name, content) in files {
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
            price_frontier: TierPrice::new(Decimal::ZERO, Decimal::ZERO),
            price_cheap: TierPrice::new(Decimal::ZERO, Decimal::ZERO),
        }
    }

    fn finding() -> AnalystFinding {
        AnalystFinding {
            thesis: "oversold bounce".to_string(),
            key_levels: vec!["61500".to_string()],
            confidence: 0.7,
        }
    }

    fn debate() -> DebateOutcome {
        DebateOutcome {
            bull: "bull case".to_string(),
            bear: "bear case".to_string(),
            synthesis: "modest long bias".to_string(),
        }
    }

    #[tokio::test]
    async fn run_architect_parses_a_real_valid_spec_and_its_stated_metrics() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let envelope =
            format!(r#"{{"spec": {SPEC_JSON}, "stated_metrics": {{"risk_reward": "2.0"}}}}"#);
        let provider =
            MockProvider::default().with_fixture(roles::ARCHITECT, Tier::Frontier, envelope);
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let output = run_architect(
            &router,
            &prompts,
            "BTC-USD.X",
            "mean reversion on BTC",
            &finding(),
            &debate(),
            None,
            false,
            roles::ARCHITECT,
        )
        .await
        .unwrap();

        match output.spec {
            AnySpec::V1(spec) => assert_eq!(spec.id, "btc-reversion-v1"),
            AnySpec::V2(_) => panic!("expected V1"),
        }
        assert_eq!(output.claims.risk_reward, Some(Decimal::from(2)));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_architect_treats_null_stated_metrics_as_default_claims_without_reasking() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let envelope = format!(r#"{{"spec": {SPEC_JSON}, "stated_metrics": null}}"#);
        let provider =
            MockProvider::default().with_fixture(roles::ARCHITECT, Tier::Frontier, envelope);
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let output = run_architect(
            &router,
            &prompts,
            "BTC-USD.X",
            "mean reversion on BTC",
            &finding(),
            &debate(),
            None,
            false,
            roles::ARCHITECT,
        )
        .await
        .unwrap();

        assert_eq!(output.claims, StatedMetrics::default());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The published v0.2 short-side example, read rather than hand-written —
    /// a fabricated "short spec" that did not actually parse would make these
    /// tests pass for the wrong reason.
    const SHORT_SPEC_JSON: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contracts/schemas/examples/v0.2/short-spy-trend.json"
    ));

    fn short_spec_on(symbol: &str) -> String {
        SHORT_SPEC_JSON.replace("\"SPY.US\"", &format!("\"{symbol}\""))
    }

    fn short_spec_provider(symbol: &str) -> MockProvider {
        let envelope = format!(
            r#"{{"spec": {}, "stated_metrics": {{}}}}"#,
            short_spec_on(symbol)
        );
        MockProvider::default()
            .with_fixture(roles::ARCHITECT, Tier::Frontier, envelope.clone())
            .with_fixture(
                format!("{}:reask", roles::ARCHITECT),
                Tier::Frontier,
                envelope,
            )
    }

    /// A long-only brief must REFUSE a short spec, not merely have asked for
    /// long in its objective text.
    #[tokio::test]
    async fn a_long_only_brief_refuses_a_short_spec() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let router = Router::new(
            short_spec_provider("SOXL.US"),
            test_router_config(),
            NoopSleeper,
        );

        let err = run_architect(
            &router,
            &prompts,
            "SOXL.US",
            "long-only",
            &finding(),
            &debate(),
            None,
            true,
            roles::ARCHITECT,
        )
        .await
        .unwrap_err();

        assert!(matches!(err, PipelineError::InvalidSpec(_)), "got {err:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The control, and the one that proves the refusal comes from the FLAG
    /// rather than from something else about the fixture. Same short spec, same
    /// everything, `long_only: false` — and it parses.
    #[tokio::test]
    async fn a_brief_that_is_not_long_only_still_accepts_a_short_spec() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let router = Router::new(
            short_spec_provider("SPY.US"),
            test_router_config(),
            NoopSleeper,
        );

        let output = run_architect(
            &router,
            &prompts,
            "SPY.US",
            "short trend",
            &finding(),
            &debate(),
            None,
            false,
            roles::ARCHITECT,
        )
        .await
        .expect("a short spec is fine when the brief does not forbid it");

        assert_eq!(output.spec.side(), SpecSide::Short);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The refusal rides the EXISTING bounded re-ask rather than a second
    /// mechanism: a model that shorts on the first attempt is told why and gets
    /// one chance to fix it. Proven by giving the re-ask a long spec and
    /// requiring the call to succeed.
    #[tokio::test]
    async fn a_short_spec_is_re_asked_and_the_repaired_long_spec_is_accepted() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let provider = MockProvider::default()
            .with_fixture(
                roles::ARCHITECT,
                Tier::Frontier,
                format!(
                    r#"{{"spec": {}, "stated_metrics": {{}}}}"#,
                    short_spec_on("SOXL.US")
                ),
            )
            .with_fixture(
                format!("{}:reask", roles::ARCHITECT),
                Tier::Frontier,
                envelope_on("SOXL.US"),
            );
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let output = run_architect(
            &router,
            &prompts,
            "SOXL.US",
            "long-only",
            &finding(),
            &debate(),
            None,
            true,
            roles::ARCHITECT,
        )
        .await
        .expect("the re-ask returned a long spec, which satisfies the constraint");

        assert_eq!(output.spec.side(), SpecSide::Long);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A v0.2 spec on `symbol`, derived from the published example so it is
    /// known to parse; only the traded instrument differs.
    fn spec_on(symbol: &str) -> String {
        short_spec_on(symbol).replace("\"side\": \"short\"", "\"side\": \"long\"")
    }

    fn envelope_on(symbol: &str) -> String {
        format!(r#"{{"spec": {}, "stated_metrics": {{}}}}"#, spec_on(symbol))
    }

    /// #100: a SOXS brief that comes back as a SOXL spec must not be accepted.
    /// Accepting it files a SOXL strategy under the SOXS lineage, backtests it
    /// locally over SOXS bars and at core-api over SOXL bars, and feeds the
    /// lineage rejection reasons about another instrument. Both attempts are
    /// wrong here, so the call fails and the error names both instruments.
    #[tokio::test]
    async fn a_spec_for_another_instrument_is_refused() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let provider = MockProvider::default()
            .with_fixture(roles::ARCHITECT, Tier::Frontier, envelope_on("SOXL.US"))
            .with_fixture(
                format!("{}:reask", roles::ARCHITECT),
                Tier::Frontier,
                envelope_on("SOXL.US"),
            );
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let err = run_architect(
            &router,
            &prompts,
            "SOXS.US",
            "short-horizon mean-reversion",
            &finding(),
            &debate(),
            None,
            false,
            roles::ARCHITECT,
        )
        .await
        .unwrap_err();

        assert!(matches!(err, PipelineError::InvalidSpec(_)), "got {err:?}");
        let text = err.to_string();
        assert!(
            text.contains("SOXS.US") && text.contains("SOXL.US"),
            "{text}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The brief names ONE instrument; a universe that adds a second is not
    /// that brief either (and the factory backtester refuses it anyway).
    #[tokio::test]
    async fn a_universe_wider_than_the_briefed_instrument_is_refused() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let two = format!(
            r#"{{"spec": {}, "stated_metrics": {{}}}}"#,
            spec_on("SOXS.US").replace("\"SOXS.US\"", "\"SOXS.US\", \"SOXL.US\"")
        );
        let provider = MockProvider::default()
            .with_fixture(roles::ARCHITECT, Tier::Frontier, two.clone())
            .with_fixture(format!("{}:reask", roles::ARCHITECT), Tier::Frontier, two);
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let err = run_architect(
            &router,
            &prompts,
            "SOXS.US",
            "short-horizon mean-reversion",
            &finding(),
            &debate(),
            None,
            false,
            roles::ARCHITECT,
        )
        .await
        .unwrap_err();

        assert!(matches!(err, PipelineError::InvalidSpec(_)), "got {err:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The refusal rides the bounded re-ask: told the right instrument, a
    /// model that fixes it is accepted, and the hint it was sent names the
    /// instrument it must trade.
    #[tokio::test]
    async fn a_wrong_instrument_is_re_asked_and_the_corrected_spec_is_accepted() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let provider = SequencedProvider {
            seen: seen.clone(),
            replies: Arc::new(Mutex::new(vec![
                envelope_on("SOXL.US"),
                envelope_on("SOXS.US"),
            ])),
        };
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let output = run_architect(
            &router,
            &prompts,
            "SOXS.US",
            "short-horizon mean-reversion",
            &finding(),
            &debate(),
            None,
            false,
            roles::ARCHITECT,
        )
        .await
        .expect("the re-ask traded the briefed instrument");

        match output.spec.universe() {
            contracts::spec::Universe::Static(u) => assert_eq!(u.symbols, vec!["SOXS.US"]),
            other => panic!("expected a static universe, got {other:?}"),
        }
        let captured = seen.lock().unwrap();
        assert_eq!(captured.len(), 2, "exactly one re-ask");
        let hint = &captured[1].messages[2].content;
        assert!(
            hint.contains("SOXS.US"),
            "re-ask hint must name the instrument: {hint}"
        );
        drop(captured);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_architect_returns_invalid_spec_when_spec_key_is_missing() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let envelope = r#"{"stated_metrics": {}}"#.to_string();
        let provider = MockProvider::default()
            .with_fixture(roles::ARCHITECT, Tier::Frontier, envelope.clone())
            .with_fixture(
                format!("{}:reask", roles::ARCHITECT),
                Tier::Frontier,
                envelope,
            );
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let err = run_architect(
            &router,
            &prompts,
            "BTC-USD.X",
            "mean reversion on BTC",
            &finding(),
            &debate(),
            None,
            false,
            roles::ARCHITECT,
        )
        .await
        .unwrap_err();

        assert!(matches!(err, PipelineError::InvalidSpec(_)));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_architect_reasks_once_and_succeeds_on_the_second_attempt() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let envelope = format!(r#"{{"spec": {SPEC_JSON}, "stated_metrics": {{}}}}"#);
        // The first attempt is well-formed JSON that violates the SCHEMA — a
        // signal id with a hyphen, against `^[a-z0-9_]{1,32}$`. That is the
        // failure seen live on 2026-08-12, and the one a blind "return valid
        // JSON" hint cannot repair: the response already was valid JSON.
        let schema_invalid = format!(
            r#"{{"spec": {}, "stated_metrics": {{}}}}"#,
            SPEC_JSON.replace(r#""id": "dip""#, r#""id": "bad-dip""#)
        );
        let provider = MockProvider::default()
            .with_fixture(roles::ARCHITECT, Tier::Frontier, schema_invalid)
            .with_fixture(
                format!("{}:reask", roles::ARCHITECT),
                Tier::Frontier,
                envelope,
            );
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let output = run_architect(
            &router,
            &prompts,
            "BTC-USD.X",
            "mean reversion on BTC",
            &finding(),
            &debate(),
            None,
            false,
            roles::ARCHITECT,
        )
        .await
        .unwrap();

        assert!(matches!(output.spec, AnySpec::V1(_)));
        std::fs::remove_dir_all(&dir).ok();
    }

    // Captures every request the router sends across an entire run (unlike
    // `MockProvider`'s per-label fixtures), so it can distinguish the first
    // attempt from the re-ask by call order.
    #[derive(Clone)]
    struct SequencedProvider {
        seen: Arc<Mutex<Vec<CompletionRequest>>>,
        replies: Arc<Mutex<Vec<String>>>,
    }

    impl Provider for SequencedProvider {
        async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
            self.seen.lock().unwrap().push(req.clone());
            let text = self.replies.lock().unwrap().remove(0);
            Ok(CompletionResponse {
                stop: llm::StopReason::Complete,
                text,
                model: ModelId("test-model".to_string()),
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    ..Default::default()
                },
            })
        }
    }

    /// The re-ask must SHOW the model what it wrote, not just describe what
    /// was wrong with it.
    ///
    /// It used to send one user message — hint plus the original brief — so the
    /// model was told "`4h` is not one of [...]" while never seeing the reply
    /// containing `4h`. It regenerated from scratch and, with a brief that says
    /// "hold hours not days", chose `4h` again. Observed 2026-08-18 on ETH and
    /// SOXS in the same cycle, both after a hint that already named the exact
    /// violation.
    #[tokio::test]
    async fn the_reask_replays_the_rejected_response_as_an_assistant_turn() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let good = format!(r#"{{"spec": {SPEC_JSON}, "stated_metrics": {{}}}}"#);
        // A real schema violation of the shape seen live: an enum value the
        // schema does not allow.
        let bad = format!(
            r#"{{"spec": {}, "stated_metrics": {{}}}}"#,
            SPEC_JSON.replace(r#""timeframe": "1h""#, r#""timeframe": "4h""#)
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let provider = SequencedProvider {
            seen: seen.clone(),
            replies: Arc::new(Mutex::new(vec![bad.clone(), good])),
        };
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        run_architect(
            &router,
            &prompts,
            "BTC-USD.X",
            "mean reversion on BTC",
            &finding(),
            &debate(),
            None,
            false,
            roles::ARCHITECT,
        )
        .await
        .expect("the repaired second attempt parses");

        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "one attempt plus one re-ask");
        let reask = &requests[1];

        let roles: Vec<_> = reask.messages.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![Role::User, Role::Assistant, Role::User],
            "the re-ask must be a repair TURN, not a restated request"
        );
        assert_eq!(
            reask.messages[1].content, bad,
            "the assistant turn must be the rejected response verbatim —              paraphrasing it is what left the model nothing to correct"
        );
        assert!(
            reask.messages[2].content.contains("4h"),
            "and the correction must name the offending value"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_architect_adds_a_json_corrective_hint_only_on_the_reask() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let envelope = format!(r#"{{"spec": {SPEC_JSON}, "stated_metrics": {{}}}}"#);
        // Well-formed JSON that violates the SCHEMA — a signal id with a hyphen
        // against `^[a-z0-9_]{1,32}$`. This is the failure seen live on
        // 2026-08-12, and precisely the one a blind "return valid JSON" hint
        // cannot repair, because the response already was valid JSON.
        let schema_invalid = format!(
            r#"{{"spec": {}, "stated_metrics": {{}}}}"#,
            SPEC_JSON.replace(r#""id": "dip""#, r#""id": "bad-dip""#)
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let provider = SequencedProvider {
            seen: seen.clone(),
            replies: Arc::new(Mutex::new(vec![schema_invalid, envelope])),
        };
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        run_architect(
            &router,
            &prompts,
            "BTC-USD.X",
            "mean reversion on BTC",
            &finding(),
            &debate(),
            None,
            false,
            roles::ARCHITECT,
        )
        .await
        .unwrap();

        let captured = seen.lock().unwrap();
        assert_eq!(captured.len(), 2, "expected exactly one re-ask call");
        let first_content = &captured[0].messages[0].content;
        // The hint is the LAST turn now: the re-ask replays the original
        // request and the rejected reply before correcting it, so index 0 is
        // the original brief.
        let reask_content = &captured[1]
            .messages
            .last()
            .expect("re-ask carries messages")
            .content;
        assert!(
            !first_content.contains("not valid JSON"),
            "first attempt must not carry the corrective hint, got: {first_content}"
        );
        assert!(
            reask_content.contains("Your previous response was rejected"),
            "re-ask must carry the corrective hint, got: {reask_content}"
        );
        // The whole point of the re-ask: it must say WHAT was wrong. A blind
        // "return valid JSON" hint cannot fix a response that was already valid
        // JSON and merely violated the schema — the architect then fails the
        // same way twice and the brief is lost. Observed live on 2026-08-12:
        // ids with hyphens against `^[a-z0-9_]{1,32}$`, and a negative
        // `entry_z` against `minimum: 0.5`, both re-asked blind and both
        // failing identically the second time.
        assert!(
            reask_content.contains("bad-dip") || reask_content.contains("pattern"),
            "re-ask must quote the actual validation error so the model can fix \
             the specific violation, got: {reask_content}"
        );
        // Still carried, but in the FIRST turn now rather than concatenated
        // into the hint — the re-ask is a conversation (request, rejected
        // reply, correction), so assert across it rather than on one message.
        let whole_reask: String = captured[1]
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            whole_reask.contains("mean reversion on BTC"),
            "re-ask must still carry the original prompt content, got: {whole_reask}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The architect must be TOLD which instrument it is designing for.
    ///
    /// For the whole life of this stage it was not: only the objective and the
    /// two upstream summaries reached the model, so it inferred the instrument
    /// from prose, and inferred it wrong every time. A BTC-USD.X brief filed 23
    /// consecutive versions as `eurusd-1h-mean-reversion-tight-risk`, and the
    /// ETH-USD.X brief filed itself as `btc-trend-breakout-conservative`.
    ///
    /// The objective here deliberately says "BTC" while the briefed instrument
    /// is ETH-USD.X. An implementation that satisfies this assertion only
    /// because the objective happens to name the instrument cannot pass.
    #[tokio::test]
    async fn architect_prompt_states_the_briefed_instrument() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let envelope = format!(
            r#"{{"spec": {}, "stated_metrics": {{}}}}"#,
            SPEC_JSON.replace("BTC-USD.X", "ETH-USD.X")
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let provider = SequencedProvider {
            seen: seen.clone(),
            replies: Arc::new(Mutex::new(vec![envelope])),
        };
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        run_architect(
            &router,
            &prompts,
            "ETH-USD.X",
            "mean reversion on BTC",
            &finding(),
            &debate(),
            None,
            false,
            roles::ARCHITECT,
        )
        .await
        .unwrap();

        let captured = seen.lock().unwrap();
        let content = &captured[0].messages[0].content;
        assert!(
            content.contains("ETH-USD.X"),
            "architect prompt must name the briefed instrument, got: {content}"
        );
        drop(captured);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_architect_returns_invalid_spec_when_malformed_twice() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let provider = MockProvider::default()
            .with_fixture(roles::ARCHITECT, Tier::Frontier, "not even json")
            .with_fixture(
                format!("{}:reask", roles::ARCHITECT),
                Tier::Frontier,
                "still not json",
            );
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let err = run_architect(
            &router,
            &prompts,
            "BTC-USD.X",
            "mean reversion on BTC",
            &finding(),
            &debate(),
            None,
            false,
            roles::ARCHITECT,
        )
        .await
        .unwrap_err();

        assert!(matches!(err, PipelineError::InvalidSpec(_)));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn run_architect_errors_with_missing_prompt_when_architect_md_is_absent() {
        let dir = temp_prompts_dir(&[]);
        let prompts = PromptStore::load(&dir);
        let provider = MockProvider::default();
        let router = Router::new(provider, test_router_config(), NoopSleeper);

        let err = run_architect(
            &router,
            &prompts,
            "BTC-USD.X",
            "objective",
            &finding(),
            &debate(),
            None,
            false,
            roles::ARCHITECT,
        )
        .await
        .unwrap_err();

        assert!(matches!(err, PipelineError::MissingPrompt(role) if role == "architect"));
        std::fs::remove_dir_all(&dir).ok();
    }

    // NOTE: Router<P, S>'s `provider` field is private, so (mirroring
    // analyst.rs's and debate.rs's own test modules) this fake holds a
    // shared Arc<Mutex<..>> handle that the test clones *before* moving
    // the provider into Router::new. It asserts that the objective, the
    // analyst thesis, the debate synthesis, and prior critique reasons
    // all actually reach the outbound CompletionRequest sent to the
    // model — not just that they're threaded through function arguments.
    #[derive(Clone)]
    struct CapturingProvider {
        seen: Arc<Mutex<Vec<CompletionRequest>>>,
        reply_text: String,
    }

    impl Provider for CapturingProvider {
        async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
            self.seen.lock().unwrap().push(req.clone());
            Ok(CompletionResponse {
                stop: llm::StopReason::Complete,
                text: self.reply_text.clone(),
                model: ModelId("test-model".to_string()),
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    ..Default::default()
                },
            })
        }
    }

    #[tokio::test]
    async fn run_architect_splices_objective_analyst_debate_and_prior_reasons_into_the_prompt() {
        let dir = temp_prompts_dir(&[(roles::ARCHITECT, "You are the strategy architect.")]);
        let prompts = PromptStore::load(&dir);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let envelope = format!(r#"{{"spec": {SPEC_JSON}, "stated_metrics": {{}}}}"#);
        let provider = CapturingProvider {
            seen: seen.clone(),
            reply_text: envelope,
        };
        let router = Router::new(provider, test_router_config(), NoopSleeper);
        let prior_reasons = vec!["risk/reward below 1.5 floor".to_string()];

        run_architect(
            &router,
            &prompts,
            "BTC-USD.X",
            "mean reversion on BTC",
            &finding(),
            &debate(),
            Some(&prior_reasons),
            false,
            roles::ARCHITECT,
        )
        .await
        .unwrap();

        let captured = seen.lock().unwrap();
        assert_eq!(captured.len(), 1);
        let sent_content = &captured[0].messages[0].content;
        assert!(
            sent_content.contains("mean reversion on BTC"),
            "expected prompt to contain the objective, got: {sent_content}"
        );
        assert!(
            sent_content.contains("oversold bounce"),
            "expected prompt to contain the analyst thesis, got: {sent_content}"
        );
        assert!(
            sent_content.contains("modest long bias"),
            "expected prompt to contain the debate synthesis, got: {sent_content}"
        );
        assert!(
            sent_content.contains("risk/reward below 1.5 floor"),
            "expected prompt to contain the prior critique reason, got: {sent_content}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
