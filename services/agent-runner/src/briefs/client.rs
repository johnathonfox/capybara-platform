//! core-api's `/briefs` service routes (DECISIONS 22), as the brief worker
//! sees them. core-api owns every brief's state and reads the verdict from
//! its own promotion records; the worker claims, keeps its lease, and
//! reports what it registered and what the run cost.

use contracts::run_fingerprint::RunFingerprint;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Deserialize)]
pub struct ClaimedBrief {
    pub id: String,
    pub instrument_id: String,
    pub objective: String,
    pub long_only: bool,
    /// The lineage core-api fixed when the brief was created.
    pub strategy_id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Claimed {
    pub run_id: i64,
    pub brief: ClaimedBrief,
}

#[derive(Debug, Deserialize)]
struct ClaimResp {
    claimed: Claimed,
    #[serde(with = "rust_decimal::serde::str")]
    remaining_usd: Decimal,
}

#[derive(Debug)]
pub enum ClaimOutcome {
    Work {
        claimed: Box<Claimed>,
        remaining_usd: Decimal,
    },
    Nothing,
    /// The day's cap cannot hold another run at this run cap.
    BudgetExhausted,
}

/// What a run cost and recorded (core-api's `RunIn`).
#[derive(Debug, Clone, Serialize)]
pub struct RunReport {
    pub run_id: i64,
    #[serde(with = "rust_decimal::serde::str")]
    pub cost_usd: Decimal,
    pub tokens_in: Option<i64>,
    pub tokens_out: Option<i64>,
    pub models: Option<Value>,
    pub transcript: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<RunFingerprint>,
}

/// Why a run failed, as core-api's `/fail` takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub reason: String,
    /// A `contracts::brief_ops::run_error` class.
    pub class: &'static str,
    pub retryable: bool,
    /// Stopped by its own run cap.
    pub budget: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("core-api {status}: {body}")]
    Status { status: u16, body: String },
    #[error("core-api transport: {0}")]
    Transport(String),
}

impl ClientError {
    /// Worth sending again: core-api did not answer, or answered 5xx. A 4xx
    /// is core-api's decision about this report and will not change.
    pub fn transient(&self) -> bool {
        match self {
            ClientError::Transport(_) => true,
            ClientError::Status { status, .. } => *status >= 500,
        }
    }
}

#[derive(Clone)]
pub struct BriefsClient {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl BriefsClient {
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

    fn ok(status: u16, text: String) -> Result<String, ClientError> {
        if (200..300).contains(&status) {
            Ok(text)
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
                "/briefs/claim",
                &json!({ "run_cap_usd": run_cap_usd.to_string() }),
            )
            .await?;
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

    /// Extend the lease. `Ok(false)` when this run no longer holds the brief.
    pub async fn heartbeat(&self, brief_id: &str, run_id: i64) -> Result<bool, ClientError> {
        let (status, text) = self
            .post(
                &format!("/briefs/{brief_id}/heartbeat"),
                &json!({ "run_id": run_id }),
            )
            .await?;
        match status {
            409 => Ok(false),
            s => Self::ok(s, text).map(|_| true),
        }
    }

    /// The run registered `(strategy_id, version)`: from here on core-api
    /// never authors this brief again.
    pub async fn registered(
        &self,
        brief_id: &str,
        run_id: i64,
        strategy_id: &str,
        version: i32,
    ) -> Result<(), ClientError> {
        let (status, text) = self
            .post(
                &format!("/briefs/{brief_id}/registered"),
                &json!({ "run_id": run_id, "strategy_id": strategy_id, "version": version }),
            )
            .await?;
        Self::ok(status, text).map(|_| ())
    }

    /// The run's result. `runner_verdict` is the worker's own local reading,
    /// stored for comparison only: core-api's promotion record decides.
    pub async fn result(
        &self,
        brief_id: &str,
        run: &RunReport,
        strategy_id: &str,
        version: i32,
        runner_verdict: Option<&str>,
    ) -> Result<Value, ClientError> {
        let (status, text) = self
            .post(
                &format!("/briefs/{brief_id}/result"),
                &json!({ "run": run, "strategy_id": strategy_id, "version": version,
                         "runner_verdict": runner_verdict }),
            )
            .await?;
        let text = Self::ok(status, text)?;
        serde_json::from_str(&text)
            .map_err(|e| ClientError::Transport(format!("decode result: {e}")))
    }

    /// `registered`: the version the run registered, if it did. core-api
    /// then never authors the brief again, whether or not `/registered`
    /// arrived.
    pub async fn fail(
        &self,
        brief_id: &str,
        run: &RunReport,
        failure: &Failure,
        registered: Option<&crate::promote::Registered>,
    ) -> Result<(), ClientError> {
        let (status, text) = self
            .post(
                &format!("/briefs/{brief_id}/fail"),
                &json!({ "run": run, "reason": failure.reason, "error_class": failure.class,
                         "retryable": failure.retryable, "budget": failure.budget,
                         "strategy_id": registered.map(|r| r.id.as_str()),
                         "version": registered.map(|r| r.version) }),
            )
            .await?;
        Self::ok(status, text).map(|_| ())
    }
}
