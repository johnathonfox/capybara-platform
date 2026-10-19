//! core-api's "Ask the analyst" routes (DECISIONS 24), as the levels worker
//! sees them. core-api owns every ask and checks every proposal itself; the
//! worker only claims, reports and fails.

use contracts::levels_ask::{AnalystContext, AnalystProposal, AnalystRun};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Deserialize)]
pub struct ClaimedAsk {
    pub id: String,
    pub context: AnalystContext,
}

#[derive(Debug, Deserialize)]
struct ClaimResp {
    claimed: ClaimedAsk,
    remaining_usd: Decimal,
}

/// What a claim attempt found.
#[derive(Debug)]
pub enum ClaimOutcome {
    Work {
        ask: Box<ClaimedAsk>,
        remaining_usd: Decimal,
    },
    Nothing,
    /// core-api's daily cap is spent; asks wait for tomorrow.
    BudgetExhausted,
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("core-api {status}: {body}")]
    Status { status: u16, body: String },
    #[error("core-api transport: {0}")]
    Transport(String),
}

#[derive(Clone)]
pub struct LevelsClient {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl LevelsClient {
    pub fn new(base: &str, token: &str, timeout: std::time::Duration) -> anyhow::Result<Self> {
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http: reqwest::Client::builder().timeout(timeout).build()?,
        })
    }

    async fn post(&self, path: &str, body: &Value) -> Result<(u16, String), ClientError> {
        let resp = self
            .http
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .json(body)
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

    fn ok(status: u16, text: String) -> Result<(), ClientError> {
        if (200..300).contains(&status) {
            Ok(())
        } else {
            Err(ClientError::Status {
                status,
                body: text.chars().take(300).collect(),
            })
        }
    }

    pub async fn claim(&self, run_cap_usd: Decimal) -> Result<ClaimOutcome, ClientError> {
        let (status, body) = self
            .post(
                "/levels-asks/claim",
                &serde_json::json!({ "run_cap_usd": run_cap_usd.to_string() }),
            )
            .await?;
        match status {
            204 => Ok(ClaimOutcome::Nothing),
            409 if body.contains("budget_exhausted") => Ok(ClaimOutcome::BudgetExhausted),
            200 => {
                let r: ClaimResp = serde_json::from_str(&body)
                    .map_err(|e| ClientError::Transport(format!("decode claim: {e}")))?;
                Ok(ClaimOutcome::Work {
                    ask: Box::new(r.claimed),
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
        id: &str,
        run: &AnalystRun,
        proposal: &AnalystProposal,
    ) -> Result<(), ClientError> {
        let (status, text) = self
            .post(
                &format!("/levels-asks/{id}/result"),
                &serde_json::json!({ "run": run, "proposal": proposal }),
            )
            .await?;
        Self::ok(status, text)
    }

    pub async fn fail(&self, id: &str, run: &AnalystRun, error: &str) -> Result<(), ClientError> {
        let (status, text) = self
            .post(
                &format!("/levels-asks/{id}/fail"),
                &serde_json::json!({ "run": run, "error": error }),
            )
            .await?;
        Self::ok(status, text)
    }
}
