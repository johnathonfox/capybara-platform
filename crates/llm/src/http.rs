//! Bounds on every vendor HTTP call (#102).
//!
//! `reqwest::Client::new()` sets no timeout at all. `factory::schedule::run`
//! awaits briefs one after another, so a vendor connection that accepts and
//! then stalls mid-response blocked that cycle — and every later one — forever,
//! while the pod stayed 1/1. A timeout turns the stall into an `LlmError::Http`
//! that fails ONE brief (counted as `error`), and the schedule moves on.

use std::time::Duration;

/// Default whole-request bound when `LLM_HTTP_TIMEOUT_SECS` is unset. Reasoning
/// models are slow: kimi-k3 took ~580s for a whole brief of several calls on
/// 2026-09-09 (docs/superpowers/specs/2026-09-09-llm-provider-failover.md), so
/// one call must be allowed minutes. 600s is above any single call measured
/// there and still ends a wedge within one scheduler interval.
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 600;
/// Default TCP+TLS connect bound when `LLM_HTTP_CONNECT_TIMEOUT_SECS` is unset.
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpTimeouts {
    /// The whole call: connect, send, and reading the full response body.
    pub request: Duration,
    pub connect: Duration,
}

impl HttpTimeouts {
    /// `LLM_HTTP_TIMEOUT_SECS` and `LLM_HTTP_CONNECT_TIMEOUT_SECS`.
    pub fn from_env() -> Self {
        Self {
            request: Duration::from_secs(common::config::env_parse(
                "LLM_HTTP_TIMEOUT_SECS",
                DEFAULT_REQUEST_TIMEOUT_SECS,
            )),
            connect: Duration::from_secs(common::config::env_parse(
                "LLM_HTTP_CONNECT_TIMEOUT_SECS",
                DEFAULT_CONNECT_TIMEOUT_SECS,
            )),
        }
    }

    pub fn client(&self) -> reqwest::Client {
        reqwest::Client::builder()
            .timeout(self.request)
            .connect_timeout(self.connect)
            .build()
            .expect("reqwest::Client::builder with only timeouts set never fails")
    }
}

#[cfg(test)]
pub(crate) mod testing {
    /// A server that accepts every connection and never writes a byte: the
    /// stalled-vendor shape #102 describes. Returns its base URL.
    pub(crate) async fn spawn_silent_server() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                held.push(sock); // keep it open; never answer
            }
        });
        format!("http://{addr}")
    }
}
