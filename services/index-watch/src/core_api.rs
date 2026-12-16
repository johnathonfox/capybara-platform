//! core-api's watch routes, as index-watch sees them: the service token, a
//! bounded client, and a non-2xx never mistaken for success.

use std::time::Duration;

use contracts::watch::{
    DeskScores, NewGrade, NewRecommendation, NewWatchEvent, NewWatchNews, Recommendation,
    ShortVolumeDay, WatchBoard, WatchEarnings, WatchEvent, WatchHeartbeat, WatchNews, MAX_BATCH,
};

use crate::grade::OpenGrades;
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

    /// The session days from `start` to `end` (the broker's calendar via
    /// core-api); `None` when core-api says the broker cannot answer (503).
    pub async fn market_calendar(
        &self,
        start: chrono::NaiveDate,
        end: chrono::NaiveDate,
    ) -> CoreResult<Option<Vec<contracts::watch::MarketDay>>> {
        match self
            .send(self.http.get(format!(
                "{}/market/calendar?start={start}&end={end}",
                self.base
            )))
            .await
        {
            Ok(v) => Ok(serde_json::from_value(v["days"].clone()).ok()),
            Err(CoreApiError::Status { status: 503, .. }) => Ok(None),
            Err(e) => Err(e),
        }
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

    /// Store the constituents' earnings rows.
    pub async fn post_earnings(&self, rows: &[WatchEarnings]) -> CoreResult<u64> {
        let v = self
            .send(
                self.http
                    .post(format!("{}/watch/earnings", self.base))
                    .json(rows),
            )
            .await?;
        Ok(v["stored"].as_u64().unwrap_or(0))
    }

    /// Store the constituents' EPS surprises (per-stock history).
    pub async fn post_eps_surprises(
        &self,
        rows: &[contracts::watch::WatchEpsSurprise],
    ) -> CoreResult<u64> {
        let v = self
            .send(
                self.http
                    .post(format!("{}/watch/eps-surprises", self.base))
                    .json(rows),
            )
            .await?;
        Ok(v["stored"].as_u64().unwrap_or(0))
    }

    /// Store the constituents' fundamentals (W11).
    pub async fn post_fundamentals(
        &self,
        rows: &[contracts::watch::WatchFundamentals],
    ) -> CoreResult<u64> {
        let v = self
            .send(
                self.http
                    .post(format!("{}/watch/fundamentals", self.base))
                    .json(rows),
            )
            .await?;
        Ok(v["stored"].as_u64().unwrap_or(0))
    }

    /// Store FINRA short-sale volume rows.
    pub async fn post_short_volume(&self, rows: &[ShortVolumeDay]) -> CoreResult<u64> {
        let v = self
            .send(
                self.http
                    .post(format!("{}/watch/short-volume", self.base))
                    .json(rows),
            )
            .await?;
        Ok(v["stored"].as_u64().unwrap_or(0))
    }

    /// The trade dates core-api holds short-sale volume for.
    pub async fn short_volume_days(&self, days: i64) -> CoreResult<Vec<chrono::NaiveDate>> {
        let v = self
            .send(
                self.http
                    .get(format!("{}/watch/short-volume/days?days={days}", self.base)),
            )
            .await?;
        Ok(v["days"]
            .as_array()
            .map(|a| a.iter().filter_map(|d| d.as_str()?.parse().ok()).collect())
            .unwrap_or_default())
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

    // --- The desk (DECISIONS 45) -------------------------------------------

    /// Notifying events, newest first (the risk input reads the last day).
    pub async fn recent_events(&self) -> CoreResult<Vec<WatchEvent>> {
        let v = self
            .send(
                self.http
                    .get(format!("{}/watch/events?notify=true&limit=200", self.base)),
            )
            .await?;
        Ok(serde_json::from_value(v["events"].clone()).unwrap_or_default())
    }

    pub async fn recent_news(&self) -> CoreResult<Vec<WatchNews>> {
        let v = self
            .send(self.http.get(format!("{}/watch/news?limit=300", self.base)))
            .await?;
        Ok(serde_json::from_value(v["items"].clone()).unwrap_or_default())
    }

    pub async fn post_scores(&self, s: &DeskScores) -> CoreResult<()> {
        self.send(
            self.http
                .post(format!("{}/watch/scores", self.base))
                .json(s),
        )
        .await
        .map(|_| ())
    }

    /// The last stance the rules recommended, to seed the tracker.
    pub async fn last_rules_action(&self) -> CoreResult<Option<String>> {
        let v = self
            .send(self.http.get(format!(
                "{}/watch/recommendations?source=rules&limit=1",
                self.base
            )))
            .await?;
        let recs: Vec<Recommendation> =
            serde_json::from_value(v["recommendations"].clone()).unwrap_or_default();
        Ok(recs.into_iter().next().map(|r| r.action))
    }

    /// Returns whether it was new.
    pub async fn post_recommendation(&self, r: &NewRecommendation) -> CoreResult<bool> {
        let v = self
            .send(
                self.http
                    .post(format!("{}/watch/recommendations", self.base))
                    .json(r),
            )
            .await?;
        Ok(v["inserted"].as_bool().unwrap_or(false))
    }

    pub async fn open_grades(&self) -> CoreResult<Vec<OpenGrades>> {
        let v = self
            .send(
                self.http
                    .get(format!("{}/watch/recommendations/open-grades", self.base)),
            )
            .await?;
        Ok(serde_json::from_value(v["open"].clone()).unwrap_or_default())
    }

    pub async fn post_grade(&self, id: i64, g: &NewGrade) -> CoreResult<()> {
        self.send(
            self.http
                .post(format!("{}/watch/recommendations/{id}/grades", self.base))
                .json(g),
        )
        .await
        .map(|_| ())
    }
}
