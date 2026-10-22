//! The `Router` (design doc Component 4): applies a per-tier token floor
//! (reasoning models return empty strings on a tiny budget), retries
//! `Throttled` errors with backoff via an injected `Sleeper`, strips
//! chain-of-thought leakage from the response, then meters the call's
//! `Decimal` cost. Generic over `P: Provider, S: Sleeper` — never `dyn` (see
//! `provider.rs`).

use std::time::Duration;

use rust_decimal::Decimal;

use crate::cost::{compute_cost, cost_micros};
use crate::cot::strip_cot;
use crate::error::LlmError;
use crate::provider::Provider;
use crate::sleeper::Sleeper;
use crate::types::{CompletionRequest, CompletionResponse, StopReason, Tier};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TierPrice {
    pub input_per_1k: Decimal,
    pub output_per_1k: Decimal,
    /// Input written to the prompt cache (Anthropic, 5-minute TTL).
    pub cache_write_per_1k: Decimal,
    /// Input read from the prompt cache.
    pub cache_read_per_1k: Decimal,
}

impl TierPrice {
    /// Anthropic's published ratio for a 5-minute cache write, to the input
    /// price.
    pub const CACHE_WRITE_RATIO: Decimal = Decimal::from_parts(125, 0, 0, false, 2);
    /// The general ratio for a cache read. A model that reads for less
    /// (Opus 5.5: 0.05) is metered high, never low; set
    /// `LLM_PRICE_*_CACHE_READ_PER_1K` to meter it exactly.
    pub const CACHE_READ_RATIO: Decimal = Decimal::from_parts(1, 0, 0, false, 1);

    /// Input and output prices, with the cache prices derived from the
    /// input price.
    pub fn new(input_per_1k: Decimal, output_per_1k: Decimal) -> Self {
        Self {
            input_per_1k,
            output_per_1k,
            cache_write_per_1k: input_per_1k * Self::CACHE_WRITE_RATIO,
            cache_read_per_1k: input_per_1k * Self::CACHE_READ_RATIO,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RouterConfig {
    pub token_floor_frontier: u32,
    pub token_floor_cheap: u32,
    pub max_retries: u32,
    pub retry_backoff_ms: u64,
    pub cot_start: String,
    pub cot_end: String,
    pub price_frontier: TierPrice,
    pub price_cheap: TierPrice,
}

impl RouterConfig {
    pub fn from_env() -> Self {
        Self::from_reads(|k| std::env::var(k).ok())
    }

    /// Like [`RouterConfig::from_env`], but each `LLM_*` key is first looked up
    /// as `{scope}LLM_*` and falls back to the unscoped key. Lets one process
    /// run two LLM consumers on different settings (the idea worker on
    /// `IDEA_LLM_*` beside the factory on `LLM_*`) without either leaking into
    /// the other. With no scoped keys set it is identical to `from_env`.
    pub fn from_env_scoped(scope: &str) -> Self {
        Self::from_reads(|k| crate::gate::scoped_read(scope, k))
    }

    fn from_reads(read: impl Fn(&str) -> Option<String>) -> Self {
        let parse_u32 = |k: &str, d: u32| read(k).and_then(|v| v.trim().parse().ok()).unwrap_or(d);
        let parse_u64 = |k: &str, d: u64| read(k).and_then(|v| v.trim().parse().ok()).unwrap_or(d);
        let text = |k: &str, d: &str| read(k).unwrap_or_else(|| d.to_string());
        let dec = |k: &str| parse_decimal(k, read(k), "0");
        // A tier's cache prices: set, or derived from its input price.
        let tier_price = |tier: &str| {
            let base = TierPrice::new(
                dec(&format!("LLM_PRICE_{tier}_IN_PER_1K")),
                dec(&format!("LLM_PRICE_{tier}_OUT_PER_1K")),
            );
            let or = |k: String, derived: Decimal| match read(&k) {
                Some(v) => parse_decimal(&k, Some(v), &derived.to_string()),
                None => derived,
            };
            TierPrice {
                cache_write_per_1k: or(
                    format!("LLM_PRICE_{tier}_CACHE_WRITE_PER_1K"),
                    base.cache_write_per_1k,
                ),
                cache_read_per_1k: or(
                    format!("LLM_PRICE_{tier}_CACHE_READ_PER_1K"),
                    base.cache_read_per_1k,
                ),
                ..base
            }
        };
        Self {
            token_floor_frontier: parse_u32("LLM_TOKEN_FLOOR_FRONTIER", 1024),
            token_floor_cheap: parse_u32("LLM_TOKEN_FLOOR_CHEAP", 256),
            max_retries: parse_u32("LLM_MAX_RETRIES", 3),
            retry_backoff_ms: parse_u64("LLM_RETRY_BACKOFF_MS", 500),
            cot_start: text("LLM_COT_START_MARKER", "<think>"),
            cot_end: text("LLM_COT_END_MARKER", "</think>"),
            price_frontier: tier_price("FRONTIER"),
            price_cheap: tier_price("CHEAP"),
        }
    }

    fn token_floor(&self, tier: Tier) -> u32 {
        match tier {
            Tier::Frontier => self.token_floor_frontier,
            Tier::Cheap => self.token_floor_cheap,
        }
    }

    fn price(&self, tier: Tier) -> TierPrice {
        match tier {
            Tier::Frontier => self.price_frontier,
            Tier::Cheap => self.price_cheap,
        }
    }
}

fn parse_decimal(key: &str, raw: Option<String>, default: &str) -> Decimal {
    let raw = raw.unwrap_or_else(|| default.to_string());
    raw.trim().parse().unwrap_or_else(|_| {
        // Money-adjacent: a typo'd LLM_PRICE_* falls back to the default and
        // silently meters cost as 0 (or whatever the default is). Log the
        // env-var NAME only — never the (malformed) value, which could in
        // principle be operator-supplied input.
        tracing::warn!(
            env_var = key,
            "failed to parse {key} as Decimal; using default"
        );
        default.parse().expect("default decimal literal must parse")
    })
}

pub struct Router<P: Provider, S: Sleeper> {
    provider: P,
    config: RouterConfig,
    sleeper: S,
}

impl<P: Provider, S: Sleeper> Router<P, S> {
    pub fn new(provider: P, config: RouterConfig, sleeper: S) -> Self {
        Self {
            provider,
            config,
            sleeper,
        }
    }

    /// The wrapped provider, e.g. to read a `BudgetedProvider`'s ledger
    /// after a run.
    pub fn provider(&self) -> &P {
        &self.provider
    }

    pub async fn complete(
        &self,
        mut req: CompletionRequest,
    ) -> Result<CompletionResponse, LlmError> {
        let floor = self.config.token_floor(req.tier);
        if req.max_tokens < floor {
            req.max_tokens = floor;
        }

        let mut attempt = 0u32;
        let resp = loop {
            match self.provider.complete(&req).await {
                Ok(resp) => break resp,
                Err(LlmError::Throttled) if attempt < self.config.max_retries => {
                    attempt += 1;
                    self.sleeper
                        .sleep(Duration::from_millis(
                            self.config.retry_backoff_ms * attempt as u64,
                        ))
                        .await;
                }
                Err(e) => return Err(e),
            }
        };

        // Metered first: every billed call counts, including one that is
        // refused or spends its budget before any text.
        let price = self.config.price(req.tier);
        let cost = compute_cost(&resp.usage, &price);
        metrics::counter!(
            "llm_cost_micros_total",
            "label" => req.label.clone(),
            "model" => resp.model.0.clone()
        )
        .increment(cost_micros(cost));
        metrics::counter!(
            "llm_tokens_input_total",
            "label" => req.label.clone(),
            "model" => resp.model.0.clone()
        )
        .increment(resp.usage.input_tokens as u64);
        metrics::counter!(
            "llm_tokens_output_total",
            "label" => req.label.clone(),
            "model" => resp.model.0.clone()
        )
        .increment(resp.usage.output_tokens as u64);
        for (name, tokens) in [
            (
                "llm_tokens_cache_write_total",
                resp.usage.cache_write_tokens,
            ),
            ("llm_tokens_cache_read_total", resp.usage.cache_read_tokens),
        ] {
            if tokens > 0 {
                metrics::counter!(
                    name,
                    "label" => req.label.clone(),
                    "model" => resp.model.0.clone()
                )
                .increment(u64::from(tokens));
            }
        }

        if let StopReason::Refusal { category } = &resp.stop {
            tracing::warn!(
                label = %req.label,
                model = %resp.model.0,
                category = category.as_deref().unwrap_or("none"),
                "model refused the request"
            );
            return Err(LlmError::Refused {
                category: category.clone(),
            });
        }

        let stripped = strip_cot(&resp.text, &self.config.cot_start, &self.config.cot_end);
        if stripped.unterminated {
            // Loud, because the alternative is a downstream JSON parse error
            // that blames the wrong component (2026-08-19: a 194-char
            // truncation read as "EOF while parsing a string"). The text is
            // still used if non-empty — a complete answer followed by a
            // stray opening marker is salvageable — but the operator now has
            // the cause in the log and a counter to alert on.
            tracing::warn!(
                label = %req.label,
                model = %resp.model.0,
                kept_chars = stripped.text.chars().count(),
                raw_chars = resp.text.chars().count(),
                marker = %self.config.cot_start,
                "unterminated chain-of-thought marker; dropped the tail"
            );
            metrics::counter!(
                "llm_cot_unterminated_total",
                "label" => req.label.clone(),
                "model" => resp.model.0.clone()
            )
            .increment(1);
        }
        let cleaned = stripped.text.trim().to_string();
        if cleaned.is_empty() {
            // Thinking can spend the whole budget before any text: name it,
            // because the fix (a higher max_tokens or floor) differs.
            return Err(match resp.stop {
                StopReason::MaxTokens => LlmError::TokensExhausted {
                    max_tokens: req.max_tokens,
                },
                _ => LlmError::EmptyResponse,
            });
        }
        if resp.stop == StopReason::MaxTokens {
            // Kept, as before, but never silently: a cut-short answer is
            // still an answer for prose, and a JSON caller fails its parse.
            tracing::warn!(
                label = %req.label,
                model = %resp.model.0,
                max_tokens = req.max_tokens,
                "response stopped at max_tokens; the text may be cut short"
            );
            metrics::counter!(
                "llm_truncated_total",
                "label" => req.label.clone(),
                "model" => resp.model.0.clone()
            )
            .increment(1);
        }

        Ok(CompletionResponse {
            text: cleaned,
            model: resp.model,
            usage: resp.usage,
            stop: resp.stop,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_prices_override_the_shared_ones_key_by_key() {
        let map: std::collections::HashMap<&str, &str> = [
            ("LLM_PRICE_FRONTIER_IN_PER_1K", "0.003"),
            ("LLM_PRICE_FRONTIER_OUT_PER_1K", "0.015"),
            ("IDEA_LLM_PRICE_FRONTIER_IN_PER_1K", "0.004"),
        ]
        .into_iter()
        .collect();
        let read = |k: &str| map.get(k).map(|v| v.to_string());
        let cfg = RouterConfig::from_reads(|k| crate::gate::scoped_lookup(read, "IDEA_", k));
        assert_eq!(cfg.price_frontier.input_per_1k, "0.004".parse().unwrap());
        // Not overridden: inherited from the shared key.
        assert_eq!(cfg.price_frontier.output_per_1k, "0.015".parse().unwrap());
        assert_eq!(cfg.price_cheap.input_per_1k, Decimal::ZERO);
        assert_eq!(cfg.token_floor_frontier, 1024);
    }

    /// A cache price is read like the others (scoped first), and derived
    /// from the tier's input price when unset.
    #[test]
    fn cache_prices_are_read_or_derived_from_the_input_price() {
        let map: std::collections::HashMap<&str, &str> = [
            ("IDEA_LLM_PRICE_FRONTIER_IN_PER_1K", "0.004"),
            ("IDEA_LLM_PRICE_FRONTIER_CACHE_READ_PER_1K", "0.0002"),
            ("LLM_PRICE_CHEAP_IN_PER_1K", "0.0001"),
        ]
        .into_iter()
        .collect();
        let read = |k: &str| map.get(k).map(|v| v.to_string());
        let cfg = RouterConfig::from_reads(|k| crate::gate::scoped_lookup(read, "IDEA_", k));
        let d = |s: &str| s.parse::<Decimal>().unwrap();
        assert_eq!(cfg.price_frontier.cache_read_per_1k, d("0.0002"));
        assert_eq!(cfg.price_frontier.cache_write_per_1k, d("0.005"));
        assert_eq!(cfg.price_cheap.cache_write_per_1k, d("0.000125"));
        assert_eq!(cfg.price_cheap.cache_read_per_1k, d("0.00001"));
    }

    use crate::sleeper::NoopSleeper;
    use crate::types::{Message, ModelId, Role, Usage};
    use rust_decimal::Decimal;
    use std::collections::VecDeque;
    use std::str::FromStr;
    use std::sync::Mutex;

    fn test_config() -> RouterConfig {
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

    fn req(tier: Tier, max_tokens: u32) -> CompletionRequest {
        CompletionRequest {
            tier,
            system: "sys".to_string(),
            messages: vec![Message {
                cache: false,
                role: Role::User,
                content: "ping".to_string(),
            }],
            max_tokens,
            temperature: Decimal::ZERO,
            label: "test".to_string(),
        }
    }

    fn ok_response(text: &str) -> CompletionResponse {
        CompletionResponse {
            stop: crate::types::StopReason::Complete,
            text: text.to_string(),
            model: ModelId("test-model".to_string()),
            usage: Usage {
                input_tokens: 5,
                output_tokens: 5,
                ..Default::default()
            },
        }
    }

    /// Records the `max_tokens` it was called with and always succeeds —
    /// proves the floor was actually applied to the request the provider saw.
    struct CapturingProvider {
        seen_max_tokens: Mutex<Vec<u32>>,
        reply_text: String,
    }

    impl Provider for CapturingProvider {
        async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
            self.seen_max_tokens.lock().unwrap().push(req.max_tokens);
            Ok(ok_response(&self.reply_text))
        }
    }

    /// Returns a scripted sequence of results, one per call — used to drive
    /// the retry and CoT-leak scenarios deterministically. Also counts calls
    /// so tests can assert a non-throttle error triggers exactly one attempt
    /// (no retry).
    struct ScriptedProvider {
        responses: Mutex<VecDeque<Result<CompletionResponse, LlmError>>>,
        call_count: Mutex<u32>,
    }

    impl ScriptedProvider {
        fn new(responses: Vec<Result<CompletionResponse, LlmError>>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                call_count: Mutex::new(0),
            }
        }

        fn calls(&self) -> u32 {
            *self.call_count.lock().unwrap()
        }
    }

    impl Provider for ScriptedProvider {
        async fn complete(&self, _req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
            *self.call_count.lock().unwrap() += 1;
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("no more scripted responses")
        }
    }

    #[tokio::test]
    async fn token_floor_raises_max_tokens_below_the_configured_floor() {
        let provider = CapturingProvider {
            seen_max_tokens: Mutex::new(vec![]),
            reply_text: "ok".to_string(),
        };
        let router = Router::new(provider, test_config(), NoopSleeper);

        router.complete(req(Tier::Frontier, 10)).await.unwrap();

        assert_eq!(router.provider.seen_max_tokens.lock().unwrap()[0], 1024);
    }

    #[tokio::test]
    async fn token_floor_leaves_max_tokens_untouched_when_already_at_or_above_the_floor() {
        let provider = CapturingProvider {
            seen_max_tokens: Mutex::new(vec![]),
            reply_text: "ok".to_string(),
        };
        let router = Router::new(provider, test_config(), NoopSleeper);

        router.complete(req(Tier::Cheap, 500)).await.unwrap();

        assert_eq!(router.provider.seen_max_tokens.lock().unwrap()[0], 500);
    }

    #[tokio::test]
    async fn retry_recovers_from_a_single_throttle_then_succeeds() {
        let provider =
            ScriptedProvider::new(vec![Err(LlmError::Throttled), Ok(ok_response("recovered"))]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let resp = router.complete(req(Tier::Cheap, 256)).await.unwrap();

        assert_eq!(resp.text, "recovered");
        assert_eq!(router.provider.calls(), 2);
    }

    #[tokio::test]
    async fn retry_gives_up_after_max_retries_when_always_throttled() {
        // max_retries = 3 => 1 initial attempt + 3 retries = 4 scripted calls.
        let provider = ScriptedProvider::new(vec![
            Err(LlmError::Throttled),
            Err(LlmError::Throttled),
            Err(LlmError::Throttled),
            Err(LlmError::Throttled),
        ]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let err = router.complete(req(Tier::Cheap, 256)).await.unwrap_err();

        assert!(matches!(err, LlmError::Throttled));
        assert_eq!(router.provider.calls(), 4);
    }

    #[tokio::test]
    async fn a_non_throttle_error_propagates_immediately_without_retrying() {
        let provider = ScriptedProvider::new(vec![Err(LlmError::Status(500, "boom".to_string()))]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let err = router.complete(req(Tier::Cheap, 256)).await.unwrap_err();

        assert!(matches!(err, LlmError::Status(500, _)));
        assert_eq!(router.provider.calls(), 1);
    }

    #[tokio::test]
    async fn cot_leak_is_stripped_from_the_response_text() {
        let provider = ScriptedProvider::new(vec![Ok(ok_response(
            "<think>secret plan</think>final answer",
        ))]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let resp = router.complete(req(Tier::Cheap, 256)).await.unwrap();

        assert_eq!(resp.text, "final answer");
    }

    #[tokio::test]
    async fn a_response_that_strips_to_empty_becomes_empty_response() {
        let provider =
            ScriptedProvider::new(vec![Ok(ok_response("<think>only reasoning</think>"))]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let err = router.complete(req(Tier::Cheap, 256)).await.unwrap_err();

        assert!(matches!(err, LlmError::EmptyResponse));
    }

    fn stopped(text: &str, stop: StopReason) -> CompletionResponse {
        CompletionResponse {
            stop,
            ..ok_response(text)
        }
    }

    /// A refusal is named and not retried; it was billed, and a retry of the
    /// same input is refused again.
    #[tokio::test]
    async fn a_refusal_is_named_and_not_retried() {
        let provider = ScriptedProvider::new(vec![Ok(stopped(
            "",
            StopReason::Refusal {
                category: Some("cyber".into()),
            },
        ))]);
        let router = Router::new(provider, test_config(), NoopSleeper);
        let err = router.complete(req(Tier::Cheap, 256)).await.unwrap_err();
        assert!(
            matches!(&err, LlmError::Refused { category: Some(c) } if c == "cyber"),
            "{err:?}"
        );
        assert_eq!(router.provider().calls(), 1);
    }

    /// Adaptive thinking can spend `max_tokens` before any text: named, so
    /// the fix (a higher cap or floor) is obvious. Cut-short text is kept.
    #[tokio::test]
    async fn an_exhausted_budget_is_named_and_cut_short_text_is_kept() {
        let provider = ScriptedProvider::new(vec![
            Ok(stopped("", StopReason::MaxTokens)),
            Ok(stopped("half an answ", StopReason::MaxTokens)),
            Ok(stopped("", StopReason::Complete)),
        ]);
        let router = Router::new(provider, test_config(), NoopSleeper);
        let err = router.complete(req(Tier::Cheap, 700)).await.unwrap_err();
        assert!(
            matches!(err, LlmError::TokensExhausted { max_tokens: 700 }),
            "{err:?}"
        );
        let resp = router.complete(req(Tier::Cheap, 700)).await.unwrap();
        assert_eq!(resp.text, "half an answ");
        assert_eq!(resp.stop, StopReason::MaxTokens);
        // An ordinary empty answer is still EmptyResponse.
        let err = router.complete(req(Tier::Cheap, 700)).await.unwrap_err();
        assert!(matches!(err, LlmError::EmptyResponse), "{err:?}");
    }

    #[tokio::test]
    async fn a_completed_call_computes_the_decimal_cost_from_known_tokens_and_prices() {
        let mut config = test_config();
        config.price_cheap = TierPrice::new(
            Decimal::from_str("3.00").unwrap(),
            Decimal::from_str("15.00").unwrap(),
        );
        // CapturingProvider replies with usage {input: 5, output: 5} — the
        // known token counts we assert the cost against.
        let provider = ScriptedProvider::new(vec![Ok(CompletionResponse {
            stop: crate::types::StopReason::Complete,
            text: "ok".to_string(),
            model: ModelId("priced-model".to_string()),
            usage: Usage {
                input_tokens: 2_000,
                output_tokens: 500,
                ..Default::default()
            },
        })]);
        let router = Router::new(provider, config, NoopSleeper);

        // (2000/1000)*3.00 + (500/1000)*15.00 = 13.50 -> 13_500_000 micros.
        // No return value carries the cost (design doc: CompletionResponse
        // has no cost field, only usage) — this test proves the call
        // completes successfully with the priced config; `cost::tests`
        // proves the arithmetic itself.
        let resp = router.complete(req(Tier::Cheap, 256)).await.unwrap();
        assert_eq!(resp.usage.input_tokens, 2_000);
        assert_eq!(resp.usage.output_tokens, 500);
    }
}
