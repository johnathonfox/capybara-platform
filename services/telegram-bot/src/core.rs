//! A bounded HTTP client for core-api (and the in-cluster probes).
//!
//! Every call carries the bearer and `x-capybara-caller: telegram-bot` (an
//! audit label; it grants nothing). Timeouts are set: the mcp-server's client
//! has none, which `docs/verification/2026-09-16-factory-http-timeouts.md`
//! records as a gap. Responses are decoded status-aware: a non-2xx is never
//! mistaken for data, and the caller sees the status, so "could not check" is
//! always distinct from "all clear".

use std::time::Duration;

use reqwest::{Client, Method, StatusCode};
use serde_json::Value;

pub const CALLER_HEADER: &str = "x-capybara-caller";
pub const CALLER: &str = "telegram-bot";

#[derive(Clone)]
pub struct CoreApi {
    client: Client,
    base: String,
    bearer: String,
}

/// What a read produced. `Ok` is a 2xx with a JSON body; `Status` is any
/// other answer (a 404 for a disarmed router, a 503 for a passthrough that
/// could not be asked); `Unreachable` is no answer at all.
#[derive(Debug, Clone, PartialEq)]
pub enum Fetch {
    Ok(Value),
    Status(u16, Value),
    Unreachable(String),
}

impl Fetch {
    pub fn ok(&self) -> Option<&Value> {
        match self {
            Fetch::Ok(v) => Some(v),
            _ => None,
        }
    }

    /// A short reason for a failed read, with no server text in it.
    pub fn failure(&self) -> Option<String> {
        match self {
            Fetch::Ok(_) => None,
            Fetch::Status(s, _) => Some(format!("HTTP {s}")),
            Fetch::Unreachable(why) => Some(why.clone()),
        }
    }
}

pub fn client() -> Client {
    Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("reqwest client")
}

impl CoreApi {
    pub fn new(base: String, bearer: String) -> Self {
        Self {
            client: client(),
            base: base.trim_end_matches('/').to_string(),
            bearer,
        }
    }

    pub fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{}", self.base, path))
            .bearer_auth(&self.bearer)
            .header(CALLER_HEADER, CALLER)
    }

    pub async fn get(&self, path: &str) -> Fetch {
        decode(self.request(Method::GET, path).send().await).await
    }

    /// An unauthenticated in-cluster read (`/readyz`, agent-runner's own
    /// reports). No bearer leaves the pod for these.
    pub async fn get_plain(&self, url: &str) -> Fetch {
        decode(self.client.get(url).send().await).await
    }
}

async fn decode(resp: Result<reqwest::Response, reqwest::Error>) -> Fetch {
    let resp = match resp {
        Ok(r) => r,
        Err(e) => {
            let why = if e.is_timeout() {
                "timeout"
            } else if e.is_connect() {
                "connection refused"
            } else {
                "transport error"
            };
            return Fetch::Unreachable(why.to_string());
        }
    };
    let status = resp.status();
    let body = resp.bytes().await.ok();
    let json = body
        .as_deref()
        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        .unwrap_or(Value::Null);
    if status.is_success() {
        Fetch::Ok(json)
    } else {
        Fetch::Status(status.as_u16(), json)
    }
}

/// `StatusCode` re-exported for callers that match on it.
pub type Status = StatusCode;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_carries_the_bearer_and_the_caller_label() {
        let c = CoreApi::new("http://core:8080/".into(), "sekret".into());
        let req = c.request(Method::GET, "/positions").build().unwrap();
        assert_eq!(req.url().as_str(), "http://core:8080/positions");
        assert_eq!(
            req.headers()
                .get("authorization")
                .unwrap()
                .to_str()
                .unwrap(),
            "Bearer sekret"
        );
        assert_eq!(
            req.headers().get(CALLER_HEADER).unwrap().to_str().unwrap(),
            CALLER
        );
    }

    #[test]
    fn a_failed_read_names_its_kind_and_never_the_server_text() {
        let f = Fetch::Status(
            503,
            serde_json::json!({"error": "feed_status_unavailable", "message": "secret host"}),
        );
        assert_eq!(f.failure().as_deref(), Some("HTTP 503"));
        assert!(Fetch::Ok(Value::Null).failure().is_none());
        assert_eq!(
            Fetch::Unreachable("timeout".into()).failure().as_deref(),
            Some("timeout")
        );
    }
}
