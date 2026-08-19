//! Agent-runner -> registry integration (Phase 4 slice Q): run the
//! backtest, fold the gate, assemble the `PromotionReport`, and (when
//! armed via `AGENT_SUBMIT_ENABLED`) submit it to core-api's strategy
//! registry. `run_and_fold` (`backtest.rs`) is the single authoritative
//! source for the verdict — it recomputes geometry fresh from the spec
//! rather than trusting slice P's `Candidate.gate`. See
//! docs/superpowers/specs/2026-07-20-promotion-integration-design.md.

pub mod backtest;
pub mod client;
pub mod run;

use std::str::FromStr;

use backtester::BacktestConfig;
use promotion::check::{gate_config_from_env, GateConfig};
use rust_decimal::Decimal;

pub use backtest::run_and_fold;
pub use client::{HttpRegistryClient, Registered, RegistryClient, RegistryError, RemoteStatus};
pub use run::{promote, PromotionOutcome};

#[derive(Debug, thiserror::Error)]
pub enum PromoteError {
    #[error("backtest: {0}")]
    Backtest(String),
    #[error("registry: {0}")]
    Registry(#[from] RegistryError),
    #[error("misconfigured: {0}")]
    Misconfig(String),
}

/// Env-driven config: the registry write is OFF unless
/// `AGENT_SUBMIT_ENABLED=true`, mirroring `SUBMIT_ENABLED`
/// (`services/core-api/src/submit/config.rs`) and `LLM_LIVE_ENABLED`
/// (`crates/llm/src/gate.rs`) — a restarted service never auto-arms
/// registry writes. Armed without a token is a fail-fast `Misconfig`, never
/// a silent unauthenticated submit.
///
/// `bot_service_token` holds a plaintext bearer token, so `Debug` is NOT
/// derived here — `resolve`'s own tests call `.unwrap_err()` on
/// `Result<Self, PromoteError>`, which requires `Self: Debug`, so the trait
/// can't simply be dropped. `Debug` is implemented manually below with the
/// token redacted, mirroring `crates/llm/src/gate.rs`'s `ResolvedProvider`,
/// so a future `tracing::debug!(?cfg)` or `{:?}` can never leak it.
#[derive(Clone, PartialEq)]
pub struct PromoteConfig {
    pub submit_enabled: bool,
    pub core_api_url: String,
    pub bot_service_token: Option<String>,
    pub backtest: BacktestConfig,
    pub gate: GateConfig,
}

impl std::fmt::Debug for PromoteConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromoteConfig")
            .field("submit_enabled", &self.submit_enabled)
            .field("core_api_url", &self.core_api_url)
            .field(
                "bot_service_token",
                &self.bot_service_token.as_ref().map(|_| "<redacted>"),
            )
            .field("backtest", &self.backtest)
            .field("gate", &self.gate)
            .finish()
    }
}

impl PromoteConfig {
    /// Pure resolution given each var's already-read value — mirrors
    /// `llm::gate::resolve`'s hermetic seam so the "armed without a token
    /// fails fast" branch is unit-testable without racy real-`std::env`
    /// mutation across parallel tests.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve(
        submit_enabled: bool,
        bot_service_token: Option<String>,
        core_api_url: Option<String>,
        capital: Option<String>,
        fee_bps: Option<String>,
        slippage_bps: Option<String>,
        extended_slippage_bps: Option<String>,
    ) -> Result<Self, PromoteError> {
        let bot_service_token = bot_service_token.filter(|s| !s.is_empty());
        if submit_enabled && bot_service_token.is_none() {
            return Err(PromoteError::Misconfig(
                "AGENT_SUBMIT_ENABLED=true requires BOT_SERVICE_TOKEN".to_string(),
            ));
        }
        // Defaults MUST match core-api's `VerifyConfig::default()`, and the
        // keys below are core-api's own — see `from_env`. The factory's
        // pre-gate backtest is advisory (core-api re-runs everything and its
        // verdict is the only one that counts), but an advisory gate on
        // different terms is worse than none: with FACTORY_FEE_BPS defaulting
        // to 0 while core-api charged 25bps per side, the factory logged
        // `verdict: Pass` for specs the registry rejected, and its CycleStats
        // reported passes on a cycle that approved nothing (2026-08-14).
        let capital = parse_decimal_or(capital, "PROMOTION_BACKTEST_CAPITAL", "100000")?;
        let fee_bps = parse_decimal_or(fee_bps, "PROMOTION_BACKTEST_FEE_BPS", "0")?;
        let slippage_bps = parse_decimal_or(slippage_bps, "PROMOTION_BACKTEST_SLIPPAGE_BPS", "0")?;
        // Only ever charged to a spec whose `schedule.sessions` is `extended`
        // (`FillConfig::for_bar`), so a default above `slippage_bps` costs a
        // regular-session spec nothing while refusing to flatter an
        // extended-hours one with a regular-hours spread.
        let extended_slippage_bps = parse_decimal_or(
            extended_slippage_bps,
            "PROMOTION_BACKTEST_EXTENDED_SLIPPAGE_BPS",
            "25",
        )?;
        // Read from core-api's OWN keys, like every other term here. The
        // baseline above is Alpaca's crypto shave; US equities are
        // commission-free, and charging them the crypto rate is what halted a
        // roughly break-even spec on `max_drawdown_kill` in month seven of a
        // three-year window (2026-08-18).
        let equity_fee_bps = parse_decimal_or(None, "PROMOTION_BACKTEST_EQUITY_FEE_BPS", "0")?;
        let equity_slippage_bps =
            parse_decimal_or(None, "PROMOTION_BACKTEST_EQUITY_SLIPPAGE_BPS", "2")?;
        Ok(Self {
            submit_enabled,
            core_api_url: core_api_url.unwrap_or_else(|| "http://core-api:8080".to_string()),
            bot_service_token,
            backtest: BacktestConfig {
                capital,
                fee_bps,
                slippage_bps,
                extended_slippage_bps,
                equity_fee_bps: Some(equity_fee_bps),
                equity_slippage_bps: Some(equity_slippage_bps),
            },
            // core-api folds ITS gates with `gate_config_from_env`; using
            // `GateConfig::default()` here left the factory judging at
            // `min_trades: 1` while the registry required 10.
            gate: gate_config_from_env(),
        })
    }

    /// The only function that reads the real environment (mirrors
    /// `llm::gate::provider_from_env`) — a thin wrapper over `resolve`.
    pub fn from_env() -> Result<Self, PromoteError> {
        Self::resolve(
            common::config::env_parse("AGENT_SUBMIT_ENABLED", false),
            std::env::var("BOT_SERVICE_TOKEN").ok(),
            std::env::var("CORE_API_URL").ok(),
            std::env::var("PROMOTION_BACKTEST_CAPITAL").ok(),
            std::env::var("PROMOTION_BACKTEST_FEE_BPS").ok(),
            std::env::var("PROMOTION_BACKTEST_SLIPPAGE_BPS").ok(),
            std::env::var("PROMOTION_BACKTEST_EXTENDED_SLIPPAGE_BPS").ok(),
        )
    }
}

fn parse_decimal_or(
    raw: Option<String>,
    var_name: &str,
    default: &str,
) -> Result<Decimal, PromoteError> {
    let text = raw.unwrap_or_else(|| default.to_string());
    Decimal::from_str(&text)
        .map_err(|e| PromoteError::Misconfig(format!("{var_name} not a decimal: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_apply_when_nothing_is_set() {
        let cfg = PromoteConfig::resolve(false, None, None, None, None, None, None).unwrap();
        assert!(!cfg.submit_enabled);
        assert_eq!(cfg.core_api_url, "http://core-api:8080");
        assert_eq!(cfg.bot_service_token, None);
        assert_eq!(cfg.backtest.capital, Decimal::from(100_000));
        assert_eq!(cfg.backtest.fee_bps, Decimal::ZERO);
        assert_eq!(cfg.backtest.slippage_bps, Decimal::ZERO);
    }

    #[test]
    fn armed_without_a_token_fails_fast() {
        let err = PromoteConfig::resolve(true, None, None, None, None, None, None).unwrap_err();
        assert!(matches!(err, PromoteError::Misconfig(_)));
    }

    #[test]
    fn armed_with_an_empty_token_still_fails_fast() {
        let err = PromoteConfig::resolve(true, Some(String::new()), None, None, None, None, None)
            .unwrap_err();
        assert!(matches!(err, PromoteError::Misconfig(_)));
    }

    #[test]
    fn armed_with_a_token_resolves() {
        let cfg = PromoteConfig::resolve(
            true,
            Some("bot-token".to_string()),
            Some("http://core-api.internal:9090".to_string()),
            Some("50000".to_string()),
            Some("1.5".to_string()),
            Some("2.5".to_string()),
            None,
        )
        .unwrap();
        assert!(cfg.submit_enabled);
        assert_eq!(cfg.bot_service_token.as_deref(), Some("bot-token"));
        assert_eq!(cfg.core_api_url, "http://core-api.internal:9090");
        assert_eq!(cfg.backtest.capital, Decimal::from(50_000));
        assert_eq!(cfg.backtest.fee_bps, Decimal::new(15, 1));
        assert_eq!(cfg.backtest.slippage_bps, Decimal::new(25, 1));
    }

    #[test]
    fn debug_format_never_prints_the_bot_service_token() {
        let cfg = PromoteConfig::resolve(
            true,
            Some("super-secret-bot-token".to_string()),
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let debug_output = format!("{cfg:?}");
        assert!(
            !debug_output.contains("super-secret-bot-token"),
            "Debug output leaked the raw token: {debug_output}"
        );
        assert!(
            debug_output.contains("<redacted>"),
            "Debug output missing the redaction marker: {debug_output}"
        );
    }

    #[test]
    fn an_unparseable_capital_fails_fast_with_the_var_name() {
        let err = PromoteConfig::resolve(
            false,
            None,
            None,
            Some("not-a-number".to_string()),
            None,
            None,
            None,
        )
        .unwrap_err();
        match err {
            // core-api's key, not a FACTORY_* one: the factory reads the same
            // env as the registry so an advisory gate cannot drift from the
            // authoritative one. Naming the real variable is the point of the
            // error — an operator has to know which one to fix.
            PromoteError::Misconfig(msg) => {
                assert!(
                    msg.contains("PROMOTION_BACKTEST_CAPITAL"),
                    "error must name the variable actually read, got: {msg}"
                )
            }
            other => panic!("expected Misconfig, got {other:?}"),
        }
    }
}
