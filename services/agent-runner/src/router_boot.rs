//! Builds the LLM router from env at boot. Mock by default (no
//! `LLM_PROVIDER` set); a real provider requires `LLM_PROVIDER=<real>` +
//! `LLM_LIVE_ENABLED=true` + its key, else `llm::provider_from_env` fails
//! fast (see `crates/llm/src/gate.rs`). Logs the MODE only — never a key.

use llm::{AnyProvider, Router, RouterConfig, TokioSleeper};

pub fn build_from_env() -> anyhow::Result<Router<AnyProvider, TokioSleeper>> {
    let provider = llm::provider_from_env()?;
    tracing::info!(
        mode = provider.mode_label(),
        "agent-runner: llm provider resolved"
    );
    let config = RouterConfig::from_env();
    Ok(Router::new(provider, config, TokioSleeper))
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm::{CompletionRequest, Message, Role, Tier};
    use rust_decimal::Decimal;

    #[tokio::test]
    async fn default_env_builds_a_mock_router_that_completes_a_request() {
        // No LLM_PROVIDER set in the test environment => mock (the safe
        // default the design doc requires — "real spend is structurally
        // impossible by default").
        let router = build_from_env().expect("the mock router must always build");

        let req = CompletionRequest {
            tier: Tier::Cheap,
            system: "boot smoke".to_string(),
            messages: vec![Message {
                cache: false,
                role: Role::User,
                content: "ping".to_string(),
            }],
            max_tokens: 16,
            temperature: Decimal::ZERO,
            label: "boot-smoke".to_string(),
        };

        let resp = router
            .complete(req)
            .await
            .expect("the mock provider must answer");
        assert!(!resp.text.is_empty());
    }
}
