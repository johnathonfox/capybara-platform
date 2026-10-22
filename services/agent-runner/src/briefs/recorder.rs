//! `RunRecorder`: a provider wrapper that keeps one [`Turn`] per model call,
//! so a brief run's stored transcript says which model answered each role,
//! with its tokens and time. The pipeline's own `Transcript` carries the
//! output text only.
//!
//! It sits under `BudgetedProvider`, so a call the cap refuses is never made
//! and never recorded. A call that errors leaves no turn: there is no answer
//! to keep.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use llm::{CompletionRequest, CompletionResponse, LlmError, Provider, StopReason, Tier};

use crate::run_record::Turn;

#[derive(Default)]
struct Record {
    turns: Vec<Turn>,
    models: BTreeSet<String>,
}

pub struct RunRecorder<P: Provider> {
    inner: P,
    record: Arc<Mutex<Record>>,
}

fn tier_name(t: Tier) -> &'static str {
    match t {
        Tier::Frontier => "frontier",
        Tier::Cheap => "cheap",
    }
}

impl<P: Provider> RunRecorder<P> {
    pub fn new(inner: P) -> Self {
        Self {
            inner,
            record: Arc::default(),
        }
    }

    pub fn inner(&self) -> &P {
        &self.inner
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Record> {
        self.record.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Start a new run's record.
    pub fn reset(&self) {
        *self.lock() = Record::default();
    }

    /// The run's turns in call order, and the models that answered.
    pub fn snapshot(&self) -> (Vec<Turn>, Vec<String>) {
        let r = self.lock();
        (r.turns.clone(), r.models.iter().cloned().collect())
    }
}

impl<P: Provider> Provider for RunRecorder<P> {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let started = Instant::now();
        let resp = self.inner.complete(req).await?;
        let mut turn = Turn::new(&req.label, tier_name(req.tier), &resp.text);
        turn.model = Some(resp.model.0.clone());
        turn.tokens_in = Some(resp.usage.input_tokens);
        turn.tokens_out = Some(resp.usage.output_tokens);
        turn.elapsed_ms = u64::try_from(started.elapsed().as_millis()).ok();
        turn.cut_at_token_limit = resp.stop == StopReason::MaxTokens;
        let mut r = self.lock();
        r.models.insert(resp.model.0.clone());
        r.turns.push(turn);
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm::{Message, MockProvider, Role};
    use rust_decimal::Decimal;

    fn req(label: &str, tier: Tier) -> CompletionRequest {
        CompletionRequest {
            tier,
            system: "a system prompt that is never recorded".into(),
            messages: vec![Message {
                cache: false,
                role: Role::User,
                content: "a user message that is never recorded".into(),
            }],
            max_tokens: 64,
            temperature: Decimal::ZERO,
            label: label.into(),
        }
    }

    #[tokio::test]
    async fn each_answer_is_one_turn_with_its_model_and_nothing_of_the_prompt() {
        let r = RunRecorder::new(
            MockProvider::default()
                .with_fixture("analyst", Tier::Cheap, "x".repeat(5000))
                .with_fixture("architect", Tier::Frontier, "{}"),
        );
        r.complete(&req("analyst", Tier::Cheap)).await.unwrap();
        r.complete(&req("architect", Tier::Frontier)).await.unwrap();
        let (turns, models) = r.snapshot();
        assert_eq!(
            turns
                .iter()
                .map(|t| (t.role.as_str(), t.tier))
                .collect::<Vec<_>>(),
            vec![("analyst", "cheap"), ("architect", "frontier")]
        );
        assert!(turns[0].truncated && turns[0].output.chars().count() == 4000);
        assert!(turns
            .iter()
            .all(|t| t.model.is_some() && t.tokens_in.is_some()));
        assert!(!models.is_empty());
        let json = serde_json::to_string(&turns).unwrap();
        assert!(!json.contains("never recorded"), "{json}");

        r.reset();
        assert!(r.snapshot().0.is_empty());
    }
}
