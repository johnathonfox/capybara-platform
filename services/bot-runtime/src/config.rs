//! Env-driven bot-runtime configuration. One spec per process (house
//! convention): `resolve` is pure (injected values, not `std::env` directly)
//! so it's testable without racy global env mutation; `from_env` is the only
//! caller that touches the real environment.

/// Where this process's spec comes from.
///
/// `Registry` is the R-BL5 bridge: an admin's active pointer names a version,
/// and the spec BODY is fetched from the registry at that version. It is
/// deliberately not "a file plus a version number" — those two can drift, and
/// then the version a bot reports is not the spec it is running.
///
/// `File` is the explicit local/dev override, kept so the parity test and a
/// laptop run need no database. A file-mode bot reports no version at all;
/// `(strategy_id, NULL)` is the honest attribution bucket for it.
#[derive(Debug, Clone, PartialEq)]
pub enum SpecSource {
    Registry { strategy_id: String },
    File { path: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct BotConfig {
    pub spec_source: SpecSource,
    pub strategy_id: String,
    pub core_api_url: String,
    pub bot_service_token: String,
    pub kafka_brokers: String,
    pub active_poll_secs: u64,
    pub heartbeat_secs: u64,
}

/// Default seconds between active-pointer polls. Named rather than inlined per
/// the no-magic-numbers rule; overridable with `ACTIVE_POLL_SECS`.
const DEFAULT_ACTIVE_POLL_SECS: u64 = 30;

/// Default seconds between R-BL6 liveness beats, overridable with
/// `HEARTBEAT_SECS`. core-api's staleness threshold must stay a comfortable
/// MULTIPLE of this (it defaults to 180s = six beats): a threshold near the
/// interval turns one late scheduler tick into a false alarm, and a drift
/// alarm nobody trusts is worse than none.
const DEFAULT_HEARTBEAT_SECS: u64 = 30;

/// Pure resolution given each var's already-read value. `None` when NEITHER
/// `STRATEGY_ID` nor `STRATEGY_SPEC_PATH` is set — the health-only boot gate,
/// unchanged in shape.
///
/// `STRATEGY_ID` wins when both are set: the pointer is the authority, and
/// silently preferring a file would reintroduce exactly the drift between "the
/// version we claim to run" and "the spec we actually loaded" that this slice
/// exists to remove.
pub fn resolve(
    strategy_spec_path: Option<String>,
    strategy_id: Option<String>,
    core_api_url: Option<String>,
    bot_service_token: Option<String>,
    kafka_brokers: Option<String>,
    active_poll_secs: Option<String>,
    heartbeat_secs: Option<String>,
) -> Option<BotConfig> {
    let id = strategy_id.filter(|s| !s.is_empty());
    let path = strategy_spec_path.filter(|s| !s.is_empty());
    let spec_source = match (&id, path) {
        (Some(id), _) => SpecSource::Registry {
            strategy_id: id.clone(),
        },
        (None, Some(path)) => SpecSource::File { path },
        (None, None) => return None,
    };
    Some(BotConfig {
        spec_source,
        strategy_id: id.unwrap_or_default(),
        core_api_url: core_api_url.unwrap_or_else(|| "http://core-api:8080".to_string()),
        bot_service_token: bot_service_token.unwrap_or_default(),
        kafka_brokers: kafka_brokers.unwrap_or_else(|| "localhost:9092".to_string()),
        // A malformed value falls back to the default rather than aborting: a
        // mistyped poll interval must not take a trading bot down.
        active_poll_secs: active_poll_secs
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_ACTIVE_POLL_SECS),
        // Same fallback rule, same reason: a mistyped beat interval must not
        // take a trading bot down. Zero is coerced up by `beat_forever`.
        heartbeat_secs: heartbeat_secs
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_HEARTBEAT_SECS),
    })
}

/// Read the seven env vars and resolve. Neither `STRATEGY_ID` nor
/// `STRATEGY_SPEC_PATH` set means health-only boot (`main()`'s caller checks
/// for `None`), mirroring how consolidator/gateway/core-api degrade rather than
/// crash when a dependency is absent.
pub fn from_env() -> Option<BotConfig> {
    resolve(
        std::env::var("STRATEGY_SPEC_PATH").ok(),
        std::env::var("STRATEGY_ID").ok(),
        std::env::var("CORE_API_URL").ok(),
        std::env::var("BOT_SERVICE_TOKEN").ok(),
        std::env::var("KAFKA_BROKERS").ok(),
        std::env::var("ACTIVE_POLL_SECS").ok(),
        std::env::var("HEARTBEAT_SECS").ok(),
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
    fn resolve_is_none_when_neither_source_is_configured() {
        assert_eq!(resolve(None, None, None, None, None, None, None), None);
    }

    #[test]
    fn resolve_is_none_when_both_sources_are_empty_strings() {
        assert_eq!(
            resolve(
                Some(String::new()),
                Some(String::new()),
                None,
                None,
                None,
                None,
                None
            ),
            None,
            "an empty env var is unset, not a configured empty id"
        );
    }

    /// `STRATEGY_ID` selects registry mode; `STRATEGY_SPEC_PATH` is the
    /// explicit local/dev override, kept working for the parity test.
    #[test]
    fn strategy_id_selects_registry_mode_and_spec_path_selects_file_mode() {
        let registry = resolve(
            None,
            Some("btc-reversion-v1".to_string()),
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            registry.spec_source,
            SpecSource::Registry {
                strategy_id: "btc-reversion-v1".to_string()
            }
        );

        let file = resolve(
            Some("/specs/foo.json".to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            file.spec_source,
            SpecSource::File {
                path: "/specs/foo.json".to_string()
            }
        );
        assert_eq!(
            file.strategy_id, "",
            "file mode with no STRATEGY_ID sends no attribution at all"
        );
    }

    /// A deployment that sets BOTH gets registry mode. Preferring the file
    /// would let the spec being run drift from the version the pointer names —
    /// the precise failure this slice exists to remove.
    #[test]
    fn registry_mode_wins_when_both_are_set() {
        let cfg = resolve(
            Some("/specs/foo.json".to_string()),
            Some("btc-reversion-v1".to_string()),
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            cfg.spec_source,
            SpecSource::Registry {
                strategy_id: "btc-reversion-v1".to_string()
            }
        );
    }

    #[test]
    fn resolve_applies_defaults_for_everything_but_the_spec_source() {
        let cfg = resolve(
            Some("/specs/foo.json".to_string()),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(cfg.strategy_id, "");
        assert_eq!(cfg.core_api_url, "http://core-api:8080");
        assert_eq!(cfg.bot_service_token, "");
        assert_eq!(cfg.kafka_brokers, "localhost:9092");
        assert_eq!(cfg.active_poll_secs, DEFAULT_ACTIVE_POLL_SECS);
    }

    #[test]
    fn resolve_honors_every_explicit_value() {
        let cfg = resolve(
            Some("/specs/foo.json".to_string()),
            Some("btc-reversion-v1".to_string()),
            Some("http://core-api.prod:8080".to_string()),
            Some("s3cr3t".to_string()),
            Some("kafka1:9092,kafka2:9092".to_string()),
            Some("5".to_string()),
            None,
        )
        .unwrap();
        assert_eq!(cfg.strategy_id, "btc-reversion-v1");
        assert_eq!(cfg.core_api_url, "http://core-api.prod:8080");
        assert_eq!(cfg.bot_service_token, "s3cr3t");
        assert_eq!(cfg.kafka_brokers, "kafka1:9092,kafka2:9092");
        assert_eq!(cfg.active_poll_secs, 5);
    }

    /// A mistyped poll interval falls back to the default rather than aborting
    /// startup — a typo in an operational knob must not stop a strategy
    /// trading, and the default is always safe.
    #[test]
    fn a_malformed_poll_interval_falls_back_to_the_default() {
        let cfg = resolve(
            None,
            Some("s".to_string()),
            None,
            None,
            None,
            Some("soon".to_string()),
            None,
        )
        .unwrap();
        assert_eq!(cfg.active_poll_secs, DEFAULT_ACTIVE_POLL_SECS);
    }
}
