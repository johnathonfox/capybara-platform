//! Env-driven bot-runtime configuration. One spec per process (house
//! convention): `resolve` is pure (injected values, not `std::env` directly)
//! so it's testable without racy global env mutation; `from_env` is the only
//! caller that touches the real environment.

#[derive(Debug, Clone, PartialEq)]
pub struct BotConfig {
    pub strategy_spec_path: String,
    pub strategy_id: String,
    pub core_api_url: String,
    pub bot_service_token: String,
    pub kafka_brokers: String,
}

/// Pure resolution given each var's already-read value. `None` when
/// `strategy_spec_path` is unset/empty — the health-only boot gate.
pub fn resolve(
    strategy_spec_path: Option<String>,
    strategy_id: Option<String>,
    core_api_url: Option<String>,
    bot_service_token: Option<String>,
    kafka_brokers: Option<String>,
) -> Option<BotConfig> {
    let strategy_spec_path = strategy_spec_path.filter(|s| !s.is_empty())?;
    Some(BotConfig {
        strategy_spec_path,
        strategy_id: strategy_id.unwrap_or_default(),
        core_api_url: core_api_url.unwrap_or_else(|| "http://core-api:8080".to_string()),
        bot_service_token: bot_service_token.unwrap_or_default(),
        kafka_brokers: kafka_brokers.unwrap_or_else(|| "localhost:9092".to_string()),
    })
}

/// Read the five env vars and resolve. A misconfigured/absent
/// `STRATEGY_SPEC_PATH` means health-only boot (`main()`'s caller checks for
/// `None`), mirroring how consolidator/gateway/core-api degrade rather than
/// crash when a dependency is absent.
pub fn from_env() -> Option<BotConfig> {
    resolve(
        std::env::var("STRATEGY_SPEC_PATH").ok(),
        std::env::var("STRATEGY_ID").ok(),
        std::env::var("CORE_API_URL").ok(),
        std::env::var("BOT_SERVICE_TOKEN").ok(),
        std::env::var("KAFKA_BROKERS").ok(),
    )
}

/// Convert one of the spec's `f64` exit thresholds to `Decimal`, once, at the
/// live-driver boundary — mirrors `spec_engine::f64_to_decimal`'s posture
/// (that function is `pub(crate)` to spec-engine, so bot-runtime keeps its
/// own copy rather than reaching into another crate's private API).
pub fn decimal_from_f64(value: f64) -> Option<rust_decimal::Decimal> {
    rust_decimal::Decimal::from_f64_retain(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_is_none_when_spec_path_is_unset() {
        assert_eq!(resolve(None, None, None, None, None), None);
    }

    #[test]
    fn resolve_is_none_when_spec_path_is_empty_string() {
        assert_eq!(resolve(Some(String::new()), None, None, None, None), None);
    }

    #[test]
    fn resolve_applies_defaults_for_everything_but_spec_path() {
        let cfg = resolve(Some("/specs/foo.json".to_string()), None, None, None, None).unwrap();
        assert_eq!(cfg.strategy_spec_path, "/specs/foo.json");
        assert_eq!(cfg.strategy_id, "");
        assert_eq!(cfg.core_api_url, "http://core-api:8080");
        assert_eq!(cfg.bot_service_token, "");
        assert_eq!(cfg.kafka_brokers, "localhost:9092");
    }

    #[test]
    fn resolve_honors_every_explicit_value() {
        let cfg = resolve(
            Some("/specs/foo.json".to_string()),
            Some("btc-reversion-v1".to_string()),
            Some("http://core-api.prod:8080".to_string()),
            Some("s3cr3t".to_string()),
            Some("kafka1:9092,kafka2:9092".to_string()),
        )
        .unwrap();
        assert_eq!(cfg.strategy_id, "btc-reversion-v1");
        assert_eq!(cfg.core_api_url, "http://core-api.prod:8080");
        assert_eq!(cfg.bot_service_token, "s3cr3t");
        assert_eq!(cfg.kafka_brokers, "kafka1:9092,kafka2:9092");
    }
}
