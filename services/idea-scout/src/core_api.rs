//! core-api's idea routes, as the scout sees them. core-api is the only
//! writer of idea state (B2); the scout authenticates with the service token
//! and core-api's guard admits it to the service routes only. It also reads
//! one admin setting there, the daily-scan switch (DECISIONS 26), which any
//! signed-in caller may read and only an admin may change.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use contracts::admin_settings::{idea_daily_scan, IDEA_DAILY_SCAN};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
pub enum CoreApiError {
    #[error("core-api {status}: {body}")]
    Status { status: u16, body: String },
    #[error("core-api transport: {0}")]
    Transport(String),
    /// `POST /ideas/candidates` answered 409 `{"error":"scan_paused"}`: an
    /// admin paused the daily scan after this scan started. A paused day,
    /// not a failed attempt.
    #[error("core-api refused the candidates: the daily scan is paused")]
    ScanPaused,
}

/// core-api's `error` when it refuses candidates because the daily scan is
/// paused (409).
const SCAN_PAUSED_REFUSAL: &str = contracts::admin_settings::refusal::SCAN_PAUSED;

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
    /// Trading days since the symbol's last report, when one is out inside
    /// the lookback. Left off the wire when absent. A core-api without the
    /// field (`FactsIn` denies unknown fields) refuses a body that carries
    /// it, so core-api ships first: CI deploys both from one commit, and
    /// the few seconds of a rollout only delay a context to its next claim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earnings_reported_days_ago: Option<i32>,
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

/// The fields of `GET /settings/{key}`
/// (`contracts::admin_settings::SettingView`) the scout reads: who set it is
/// for the UI, which reads it from core-api itself.
#[derive(Debug, Deserialize)]
struct SettingValue {
    value: String,
    #[serde(default)]
    set_at: Option<DateTime<Utc>>,
}

/// The daily-scan setting as the scout reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanSwitch {
    pub paused: bool,
    /// When an admin last changed it; `None` while it is the default.
    /// core-api records a change only when the value changes, so with two
    /// values an `on` changed at `set_at` was paused until then.
    pub set_at: Option<DateTime<Utc>>,
}

/// The daily-scan setting, read as on or paused. Any other value, or no
/// body, is an error, never a guess: a due scan then waits for the next tick.
fn daily_scan_switch(setting: Option<SettingValue>) -> CoreResult<ScanSwitch> {
    let Some(s) = setting else {
        return Err(CoreApiError::Transport(format!(
            "{IDEA_DAILY_SCAN}: empty response"
        )));
    };
    let paused = match s.value.as_str() {
        idea_daily_scan::ON => false,
        idea_daily_scan::PAUSED => true,
        other => {
            return Err(CoreApiError::Transport(format!(
                "{IDEA_DAILY_SCAN}: unknown value {:?}",
                other.chars().take(64).collect::<String>()
            )))
        }
    };
    Ok(ScanSwitch {
        paused,
        set_at: s.set_at,
    })
}

/// A 4xx's body (`{"error": ...}`), as far as the scout reads it.
#[derive(Debug, Deserialize)]
struct Refusal {
    error: String,
}

/// core-api's refusal of candidates while the daily scan is paused, as
/// [`CoreApiError::ScanPaused`]; any other error as it was.
fn candidates_refusal(e: CoreApiError) -> CoreApiError {
    match e {
        CoreApiError::Status { status: 409, body }
            if serde_json::from_str::<Refusal>(&body)
                .is_ok_and(|r| r.error == SCAN_PAUSED_REFUSAL) =>
        {
            CoreApiError::ScanPaused
        }
        e => e,
    }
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

    /// Posts a scan's candidates. While the daily scan is paused core-api
    /// refuses them ([`CoreApiError::ScanPaused`]) and records no scan.
    pub async fn post_candidates(&self, req: &CandidatesReq) -> CoreResult<CandidatesResp> {
        self.send(
            self.req(reqwest::Method::POST, "/ideas/candidates")
                .json(req),
        )
        .await
        .map_err(candidates_refusal)?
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

    /// Whether an admin has paused the daily scan, and when it last changed
    /// (`GET /settings/idea_daily_scan`; an unset setting reads as on). A
    /// 204, or a value other than on or paused, is an error like a failed
    /// request.
    pub async fn scan_switch(&self) -> CoreResult<ScanSwitch> {
        let r: Option<SettingValue> = self
            .send(self.req(
                reqwest::Method::GET,
                &format!("/settings/{IDEA_DAILY_SCAN}"),
            ))
            .await?;
        daily_scan_switch(r)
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

    /// The body core-api serves for `GET /settings/idea_daily_scan` is a
    /// serialized `SettingView`: built from the contract type, not typed by
    /// hand, so a field core-api adds or a rename here fails this test.
    fn setting_body(value: &str, set_by: Option<&str>) -> String {
        use contracts::admin_settings::{source, SettingView};
        serde_json::to_string(&SettingView {
            key: IDEA_DAILY_SCAN.into(),
            value: value.into(),
            default: idea_daily_scan::ON.into(),
            source: if set_by.is_some() {
                source::ADMIN
            } else {
                source::DEFAULT
            }
            .into(),
            set_by: set_by.map(Into::into),
            set_at: set_by.map(|_| "2026-10-24T13:05:00Z".into()),
            changed: None,
        })
        .unwrap()
    }

    fn read(body: &str) -> CoreResult<ScanSwitch> {
        daily_scan_switch(Some(serde_json::from_str(body).unwrap()))
    }

    #[test]
    fn the_daily_scan_setting_reads_on_or_paused_and_nothing_else() {
        let set_at = Some("2026-10-24T13:05:00Z".parse::<DateTime<Utc>>().unwrap());
        let switch = |paused, set_at| ScanSwitch { paused, set_at };
        // Unset (the default) reads as on, never changed; set back to on, as
        // on since it changed.
        assert_eq!(
            read(&setting_body(idea_daily_scan::ON, None)).unwrap(),
            switch(false, None)
        );
        assert_eq!(
            read(&setting_body(idea_daily_scan::ON, Some("ops"))).unwrap(),
            switch(false, set_at)
        );
        assert_eq!(
            read(&setting_body(idea_daily_scan::PAUSED, Some("ops"))).unwrap(),
            switch(true, set_at)
        );
        // core-api's own rendering of the time (`to_rfc3339`) decodes too.
        let body = setting_body(idea_daily_scan::ON, Some("ops"))
            .replace("2026-10-24T13:05:00Z", "2026-10-24T13:05:00.123456+00:00");
        assert_eq!(
            read(&body)
                .unwrap()
                .set_at
                .unwrap()
                .timestamp_subsec_micros(),
            123_456
        );
        // A value the scout does not know, a time it cannot read, or a 204
        // is a failed read: a due scan defers rather than guess either way.
        assert!(matches!(
            read(&setting_body("off", Some("ops"))),
            Err(CoreApiError::Transport(_))
        ));
        assert!(serde_json::from_str::<SettingValue>(
            &setting_body(idea_daily_scan::ON, Some("ops"))
                .replace("2026-10-24T13:05:00Z", "today")
        )
        .is_err());
        assert!(matches!(
            daily_scan_switch(None),
            Err(CoreApiError::Transport(_))
        ));
    }

    #[test]
    fn only_a_409_scan_paused_refusal_of_candidates_reads_as_paused() {
        // core-api's error body, as its `err()` builds it.
        let body = |e: &str| serde_json::json!({ "error": e }).to_string();
        let status = |status: u16, body: String| CoreApiError::Status { status, body };
        assert!(matches!(
            candidates_refusal(status(409, body(SCAN_PAUSED_REFUSAL))),
            CoreApiError::ScanPaused
        ));
        // Any other refusal, status or body is a failed attempt as before.
        for e in [
            status(409, body("invalid: scan_date")),
            status(409, "scan_paused".into()),
            status(422, body(SCAN_PAUSED_REFUSAL)),
            status(503, String::new()),
            CoreApiError::Transport("down".into()),
        ] {
            assert!(
                !matches!(candidates_refusal(e), CoreApiError::ScanPaused),
                "not a pause"
            );
        }
    }
}
