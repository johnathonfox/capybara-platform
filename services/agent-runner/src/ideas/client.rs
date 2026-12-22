//! core-api's analysis routes for trade ideas (B2), as the worker sees them.
//! core-api owns every idea's state and re-runs the gate itself; the worker
//! only claims, reports and fails.

use chrono::NaiveDate;
use contracts::run_fingerprint::RunFingerprint;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Deserialize)]
pub struct ClaimedIdeaRow {
    pub id: String,
    pub symbol: String,
    pub origin: String,
    #[serde(default)]
    pub direction_hint: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ClaimedContext {
    pub context_id: i64,
    pub as_of_session: NaiveDate,
    pub reference_px: Option<Decimal>,
    pub shortable: Option<bool>,
    pub atr14: Option<Decimal>,
    pub earnings_in_days: Option<i32>,
    /// Absent from core-apis and contexts that predate it.
    #[serde(default)]
    pub earnings_reported_days_ago: Option<i32>,
    pub payload: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Claimed {
    pub run_id: i64,
    pub idea: ClaimedIdeaRow,
    pub context: ClaimedContext,
    #[serde(rename = "macro")]
    pub macro_snapshot: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct ClaimResp {
    claimed: Claimed,
    remaining_usd: Decimal,
}

/// What a claim attempt found.
#[derive(Debug)]
pub enum ClaimOutcome {
    Work {
        claimed: Box<Claimed>,
        remaining_usd: Decimal,
    },
    Nothing,
    /// core-api's daily cap is spent; try again tomorrow.
    BudgetExhausted,
}

/// The run report core-api records (B2 `RunIn`).
#[derive(Debug, Clone, Serialize)]
pub struct RunReport {
    pub run_id: i64,
    pub cost_usd: Decimal,
    pub tokens_in: Option<i64>,
    pub tokens_out: Option<i64>,
    pub models: Option<Value>,
    pub transcript: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<RunFingerprint>,
    pub runner_gate: Option<Value>,
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("core-api {status}: {body}")]
    Status { status: u16, body: String },
    #[error("core-api transport: {0}")]
    Transport(String),
}

#[derive(Clone)]
pub struct IdeasClient {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl IdeasClient {
    pub fn new(base: &str, token: &str, timeout: std::time::Duration) -> anyhow::Result<Self> {
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http: reqwest::Client::builder().timeout(timeout).build()?,
        })
    }

    async fn post(&self, path: &str, body: Option<&Value>) -> Result<(u16, String), ClientError> {
        let mut rb = self
            .http
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token);
        if let Some(b) = body {
            rb = rb.json(b);
        }
        let resp = rb
            .send()
            .await
            .map_err(|e| ClientError::Transport(e.without_url().to_string()))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .await
            .map_err(|e| ClientError::Transport(e.without_url().to_string()))?;
        Ok((status, text))
    }

    pub async fn claim(&self) -> Result<ClaimOutcome, ClientError> {
        let (status, body) = self.post("/ideas/claim", None).await?;
        match status {
            204 => Ok(ClaimOutcome::Nothing),
            409 if body.contains("budget_exhausted") => Ok(ClaimOutcome::BudgetExhausted),
            200 => {
                let r: ClaimResp = serde_json::from_str(&body)
                    .map_err(|e| ClientError::Transport(format!("decode claim: {e}")))?;
                Ok(ClaimOutcome::Work {
                    claimed: Box::new(r.claimed),
                    remaining_usd: r.remaining_usd,
                })
            }
            s => Err(ClientError::Status {
                status: s,
                body: body.chars().take(300).collect(),
            }),
        }
    }

    pub async fn result(
        &self,
        idea_id: &str,
        run: &RunReport,
        idea: Option<&Value>,
        rejection_reason: Option<&str>,
    ) -> Result<Value, ClientError> {
        let body = serde_json::json!({
            "run": run,
            "idea": idea,
            "rejection_reason": rejection_reason,
        });
        let (status, text) = self
            .post(&format!("/ideas/{idea_id}/result"), Some(&body))
            .await?;
        if !(200..300).contains(&status) {
            return Err(ClientError::Status {
                status,
                body: text.chars().take(300).collect(),
            });
        }
        serde_json::from_str(&text)
            .map_err(|e| ClientError::Transport(format!("decode result: {e}")))
    }

    pub async fn fail(
        &self,
        idea_id: &str,
        run: Option<&RunReport>,
        reason: &str,
        retryable: bool,
    ) -> Result<(), ClientError> {
        let body = serde_json::json!({ "run": run, "reason": reason, "retryable": retryable });
        let (status, text) = self
            .post(&format!("/ideas/{idea_id}/fail"), Some(&body))
            .await?;
        if !(200..300).contains(&status) {
            return Err(ClientError::Status {
                status,
                body: text.chars().take(300).collect(),
            });
        }
        Ok(())
    }
}
