//! core-api's watch routes, as index-watch sees them: the service token, a
//! bounded client, and a non-2xx never mistaken for success.

use std::time::Duration;

use contracts::watch::{NewWatchEvent, NewWatchNews, WatchBoard, WatchHeartbeat, MAX_BATCH};
use serde_json::{json, Value};

#[derive(Debug, thiserror::Error)]
pub enum CoreApiError {
    #[error("core-api {status}: {body}")]
    Status { status: u16, body: String },
    #[error("core-api transport: {0}")]
    Transport(String),
}

pub type CoreResult<T> = Result<T, CoreApiError>;

#[derive(Clone)]
pub struct CoreApi {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl CoreApi {
    pub fn new(base: &str, token: &str, timeout: Duration) -> anyhow::Result<Self> {
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http: reqwest::Client::builder()
                .timeout(timeout)
                .connect_timeout(Duration::from_secs(3))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        })
    }

    async fn send(&self, rb: reqwest::RequestBuilder) -> CoreResult<Value> {
        let resp = rb
            .bearer_auth(&self.token)
            .header("x-capybara-caller", "index-watch")
            .send()
            .await
            .map_err(|e| CoreApiError::Transport(e.to_string()))?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(CoreApiError::Status {
                status: status.as_u16(),
                body: body.chars().take(200).collect(),
            });
        }
        Ok(serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    /// The session phase token, from core-api's broker-backed clock.
    pub async fn session_phase(&self) -> CoreResult<Option<String>> {
        let v = self
            .send(self.http.get(format!("{}/market/session", self.base)))
            .await?;
        Ok(v["phase"].as_str().map(str::to_string))
    }

    /// Post events in batches; returns how many were new.
    pub async fn post_events(&self, events: &[NewWatchEvent]) -> CoreResult<u64> {
        let mut n = 0;
        for chunk in events.chunks(MAX_BATCH) {
            let v = self
                .send(
                    self.http
                        .post(format!("{}/watch/events", self.base))
                        .json(&json!({ "events": chunk })),
                )
                .await?;
            n += v["inserted"].as_u64().unwrap_or(0);
        }
        Ok(n)
    }

    pub async fn post_news(&self, items: &[NewWatchNews]) -> CoreResult<u64> {
        let mut n = 0;
        for chunk in items.chunks(MAX_BATCH) {
            let v = self
                .send(
                    self.http
                        .post(format!("{}/watch/news", self.base))
                        .json(&json!({ "items": chunk })),
                )
                .await?;
            n += v["inserted"].as_u64().unwrap_or(0);
        }
        Ok(n)
    }

    pub async fn put_board(&self, board: &WatchBoard, hb: &WatchHeartbeat) -> CoreResult<()> {
        self.send(
            self.http
                .put(format!("{}/watch/board", self.base))
                .json(&json!({ "board": board, "heartbeat": hb })),
        )
        .await
        .map(|_| ())
    }
}
