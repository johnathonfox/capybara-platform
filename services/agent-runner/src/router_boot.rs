//! Builds the LLM router from env at boot. Mock by default (no
//! `LLM_PROVIDER` set); a real provider requires `LLM_PROVIDER=<real>` +
//! `LLM_LIVE_ENABLED=true` + its key, else `llm::provider_from_env` fails
//! fast (see `crates/llm/src/gate.rs`). Logs the MODE only — never a key.

use llm::{
    AnyProvider, BudgetConfig, BudgetedProvider, Provider, Router, RouterConfig, TierPrice,
    TokioSleeper,
};
use rust_decimal::Decimal;

/// A provider with no spend cap: metered, never refused.
pub fn uncapped<P: Provider>(provider: P) -> BudgetedProvider<P> {
    let free = TierPrice::new(Decimal::ZERO, Decimal::ZERO);
    let config = BudgetConfig {
        run_cap: Decimal::MAX,
        price_frontier: free,
        price_cheap: free,
        allow_zero_prices: true,
    };
    BudgetedProvider::new(provider, config).expect("a positive cap with zero prices allowed")
}

/// The scheduled factory's cap per brief, `FACTORY_RUN_CAP_USD`. Unset means
/// no cap (check_overlay_policy.py requires it wherever the factory runs on
/// a priced live model); anything but a positive decimal is an error, so a
/// typo cannot uncap it.
pub fn factory_run_cap(raw: Option<String>) -> anyhow::Result<Option<Decimal>> {
    let Some(raw) = raw.filter(|r| !r.trim().is_empty()) else {
        return Ok(None);
    };
    raw.trim()
        .parse::<Decimal>()
        .ok()
        .filter(|c| *c > Decimal::ZERO)
        .map(Some)
        .ok_or_else(|| anyhow::anyhow!("FACTORY_RUN_CAP_USD={raw:?} is not a positive decimal"))
}

/// The scheduled factory's router: the shared `LLM_*` settings behind its
/// own cap.
pub fn factory_from_env() -> anyhow::Result<Router<BudgetedProvider<AnyProvider>, TokioSleeper>> {
    let provider = llm::provider_from_env()?;
    let config = RouterConfig::from_env();
    let provider = match factory_run_cap(std::env::var("FACTORY_RUN_CAP_USD").ok())? {
        Some(cap) => {
            let mut budget = BudgetConfig::from_router(&config, cap);
            // Zero prices only for the mock provider, which spends nothing.
            budget.allow_zero_prices = provider.mode_label() == "mock";
            tracing::info!(cap_usd = %cap, "factory: spend capped per brief");
            BudgetedProvider::new(provider, budget)?
        }
        None => {
            tracing::warn!("factory: FACTORY_RUN_CAP_USD is unset; its spend is not capped");
            uncapped(provider)
        }
    };
    Ok(Router::new(provider, config, TokioSleeper))
}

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

    #[test]
    fn the_factory_cap_is_absent_or_positive_never_silently_dropped() {
        assert_eq!(factory_run_cap(None).unwrap(), None);
        assert_eq!(factory_run_cap(Some(" ".into())).unwrap(), None);
        assert_eq!(
            factory_run_cap(Some("0.50".into())).unwrap(),
            Some(Decimal::new(50, 2))
        );
        for bad in ["0", "-1", "fifty", "$1"] {
            assert!(factory_run_cap(Some(bad.into())).is_err(), "{bad}");
        }
    }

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
