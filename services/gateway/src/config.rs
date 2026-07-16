//! Env-driven gateway config. Read-only fan-out, so no on/off gate.

use std::time::Duration;

use common::config::{env_or, env_parse};

#[derive(Clone)]
pub struct GatewayConfig {
    pub brokers: String,
    pub redis_url: String,
    pub core_api_url: String,
    pub conflate: Duration,
    pub max_instruments: usize,
}

impl GatewayConfig {
    pub fn from_env() -> Self {
        Self {
            brokers: env_or("KAFKA_BROKERS", "localhost:9092"),
            redis_url: env_or("REDIS_URL", "redis://localhost:6379"),
            core_api_url: env_or("CORE_API_URL", "http://localhost:8080"),
            conflate: Duration::from_millis(env_parse("CONFLATE_MS", 100u64)),
            max_instruments: env_parse("WS_MAX_INSTRUMENTS", 100usize),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_when_unset() {
        // These env vars are not set in the test environment.
        let c = GatewayConfig::from_env();
        assert_eq!(c.conflate, std::time::Duration::from_millis(100));
        assert_eq!(c.max_instruments, 100);
        assert!(c.core_api_url.starts_with("http"));
    }
}
