//! core-api's idea routes, as the scout sees them. core-api is the only
//! writer of idea state (B2); the scout authenticates with the service token
//! and core-api's guard admits it to the service routes only.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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

#[derive(Debug, Serialize)]
pub struct CandidateOut {
    pub symbol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction_hint: Option<String>,
    pub rank_score: Decimal,
    pub rank_facts: Value,
}

#[derive(Debug, Serialize)]
pub struct CandidatesReq {
    pub scan_date: NaiveDate,
    pub universe: i32,
    pub ranked: i32,
    pub candidates: Vec<CandidateOut>,
    pub dropped: BTreeMap<String, i64>,
}

#[derive(Debug, Deserialize)]
pub struct CandidatesResp {
    pub inserted: Vec<Value>,
    pub dropped: BTreeMap<String, Vec<String>>,
}

/// The fields of a claimed idea the scout needs.
#[derive(Debug, Clone, Deserialize)]
pub struct ClaimedIdea {
    pub id: String,
    pub symbol: String,
    pub origin: String,
}

#[derive(Debug, Deserialize)]
struct ClaimResp {
    ideas: Vec<ClaimedIdea>,
}

/// The typed facts core-api's gate reads (B2 `FactsIn`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Facts {
    pub reference_px: Option<Decimal>,
    pub shortable: Option<bool>,
    pub atr14: Option<Decimal>,
    pub earnings_in_days: Option<i32>,
}

#[derive(Debug, Serialize)]
pub struct ContextPut {
    pub as_of_session: NaiveDate,
    pub facts: Facts,
    pub payload: Value,
    pub source_status: Value,
}

#[derive(Debug, Deserialize)]
struct PositionRow {
    instrument_id: String,
}

impl CoreApi {
    pub fn new(base: &str, token: &str, timeout: Duration) -> anyhow::Result<Self> {
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http: reqwest::Client::builder().timeout(timeout).build()?,
        })
    }

    fn req(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token)
    }

    async fn send<T: serde::de::DeserializeOwned>(
        &self,
        rb: reqwest::RequestBuilder,
    ) -> CoreResult<Option<T>> {
        let resp = rb
            .send()
            .await
            .map_err(|e| CoreApiError::Transport(e.without_url().to_string()))?;
        let status = resp.status();
        if status == reqwest::StatusCode::NO_CONTENT {
            return Ok(None);
        }
        let body = resp
            .text()
            .await
            .map_err(|e| CoreApiError::Transport(e.without_url().to_string()))?;
        if !status.is_success() {
            return Err(CoreApiError::Status {
                status: status.as_u16(),
                body: body.chars().take(300).collect(),
            });
        }
        serde_json::from_str(&body)
            .map(Some)
            .map_err(|e| CoreApiError::Transport(format!("decode: {e}")))
    }

    pub async fn post_candidates(&self, req: &CandidatesReq) -> CoreResult<CandidatesResp> {
        self.send(
            self.req(reqwest::Method::POST, "/ideas/candidates")
                .json(req),
        )
        .await?
        .ok_or_else(|| CoreApiError::Transport("empty candidates response".into()))
    }

    pub async fn claim_context(&self, limit: u32) -> CoreResult<Vec<ClaimedIdea>> {
        let r: Option<ClaimResp> = self
            .send(self.req(
                reqwest::Method::POST,
                &format!("/ideas/context/claim?limit={limit}"),
            ))
            .await?;
        Ok(r.map(|r| r.ideas).unwrap_or_default())
    }

    pub async fn put_context(&self, id: &str, ctx: &ContextPut) -> CoreResult<()> {
        let _: Option<Value> = self
            .send(
                self.req(reqwest::Method::PUT, &format!("/ideas/{id}/context"))
                    .json(ctx),
            )
            .await?;
        Ok(())
    }

    pub async fn put_macro(
        &self,
        date: NaiveDate,
        payload: &Value,
        status: &Value,
    ) -> CoreResult<()> {
        let body = serde_json::json!({ "payload": payload, "source_status": status });
        let _: Option<Value> = self
            .send(
                self.req(reqwest::Method::PUT, &format!("/ideas/macro/{date}"))
                    .json(&body),
            )
            .await?;
        Ok(())
    }

    pub async fn fail(&self, id: &str, reason: &str, retryable: bool) -> CoreResult<()> {
        let body = serde_json::json!({ "reason": reason, "retryable": retryable });
        let _: Option<Value> = self
            .send(
                self.req(reqwest::Method::POST, &format!("/ideas/{id}/fail"))
                    .json(&body),
            )
            .await?;
        Ok(())
    }

    /// When the most recent recorded scan finished, if any. Lets a restarted
    /// scout tell that today's scan already ran (its own memory of that is
    /// lost on restart).
    pub async fn latest_scan_finished_at(&self) -> CoreResult<Option<DateTime<Utc>>> {
        #[derive(serde::Deserialize)]
        struct Scan {
            finished_at: Option<DateTime<Utc>>,
        }
        #[derive(serde::Deserialize)]
        struct Resp {
            scan: Option<Scan>,
        }
        let r: Option<Resp> = self
            .send(self.req(reqwest::Method::GET, "/ideas/scans/latest"))
            .await?;
        Ok(r.and_then(|r| r.scan).and_then(|s| s.finished_at))
    }

    /// Symbols the account holds (account-wide, per the broker positions).
    /// Only a pre-filter: core-api re-checks held names on insert.
    pub async fn held_symbols(&self) -> CoreResult<HashSet<String>> {
        let rows: Option<Vec<PositionRow>> = self
            .send(self.req(reqwest::Method::GET, "/positions"))
            .await?;
        Ok(rows
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| {
                contracts::registry::equity_symbol_of_id(&p.instrument_id).map(str::to_string)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gap #25 made `GET /positions` rows carry the broker's valuation
    /// (strings, or null). This is the exact body core-api serves for the
    /// captured positions frame (`core-api/tests/positions_http_it.rs`), plus
    /// an all-null equity row. The held-symbol pre-filter reads only
    /// `instrument_id`, so both still decode.
    #[test]
    fn position_rows_ignore_the_valuation_fields_core_api_added() {
        let body = r#"[
            {"instrument_id":"BTC-USD.X","qty":"0.00022948","avg_price":"63906.79",
             "side":"long","market_value":"14.672674","cost_basis":"14.66533",
             "unrealized_pl":"0.007344","unrealized_plpc":"0.0005","current_price":"63938.79"},
            {"instrument_id":"AAPL.US","qty":"1","avg_price":"200.25",
             "side":null,"market_value":null,"cost_basis":null,
             "unrealized_pl":null,"unrealized_plpc":null,"current_price":null}
        ]"#;
        let rows: Vec<PositionRow> = serde_json::from_str(body).unwrap();
        let ids: Vec<&str> = rows.iter().map(|r| r.instrument_id.as_str()).collect();
        assert_eq!(ids, ["BTC-USD.X", "AAPL.US"]);
        assert_eq!(
            contracts::registry::equity_symbol_of_id(&rows[1].instrument_id),
            Some("AAPL")
        );
    }
}
