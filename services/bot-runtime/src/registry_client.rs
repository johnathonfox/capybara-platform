//! The bot's READ view of the strategy registry (R-BL5).
//!
//! Selection lives in the database: `active_version` is the pointer an admin
//! sets, and `spec_at` is the spec body stored at that version. The bot never
//! writes the pointer — activation is gated on `require_admin` and this process
//! holds a service token, deliberately (see core-api's
//! `strategy_registry::http::router`).
//!
//! Kept separate from [`crate::core_api_client::CoreApiClient`] on purpose:
//! that trait is the bot's BROKER-facing surface (orders, positions, equity)
//! and its doc says so in as many words. "Which spec am I running" is
//! configuration, not a broker call, and bundling them would blur a boundary
//! that principle #2 depends on being obvious.

use crate::core_api_client::CoreApiError;

/// `GET /strategies/{id}/active`. `version` is `null` when nothing is
/// activated — a normal state, not an error.
#[derive(serde::Deserialize)]
struct ActiveView {
    version: Option<i32>,
}

/// One row of `GET /strategies/{id}`. Only these two fields are read: the spec
/// is forwarded verbatim to `contracts::spec::parse_any`, and `status` is
/// core-api's business (it refuses to activate anything not approved, so a
/// pointer already implies an approved version).
#[derive(serde::Deserialize)]
struct StrategyRowView {
    version: i32,
    spec: serde_json::Value,
}

/// Internal trait, same posture as `CoreApiClient`: only this crate implements
/// or consumes it, and it never crosses a crate boundary as a `dyn` object, so
/// the `async_fn_in_trait` lint's caller-specified auto-trait-bound concerns
/// do not apply.
#[allow(async_fn_in_trait)]
pub trait RegistryClient {
    /// The version `id` is pointed at. `Ok(None)` means nothing is active —
    /// an idle strategy, which is a normal state. It is deliberately distinct
    /// from `Err`: "nobody has activated anything" and "core-api did not
    /// answer" must never collapse, or a failed read looks like a deliberate
    /// deactivation and takes a running bot down.
    async fn active_version(&self, id: &str) -> Result<Option<i32>, CoreApiError>;

    /// The spec body at `(id, version)`, as JSON text ready for
    /// `contracts::spec::parse_any`. `Ok(None)` when the registry does not list
    /// that version.
    async fn spec_at(&self, id: &str, version: i32) -> Result<Option<String>, CoreApiError>;

    /// Report the version this process booted, plus what it holds at the first
    /// bar close it saw (`marks`, as `(instrument_id, signed_qty, mark_px)`).
    ///
    /// core-api decides whether this is a HANDOVER — the restart-≠-handover
    /// comparison lives there, in a transaction, so there is exactly one
    /// implementation of the trap and a retry is a no-op. This call is
    /// deliberately dumb: it reports an observation and draws no conclusion.
    async fn report_running_version(
        &self,
        id: &str,
        version: i32,
        ts_ns: i64,
        marks: &[(String, rust_decimal::Decimal, rust_decimal::Decimal)],
    ) -> Result<(), CoreApiError>;

    /// R-BL6 liveness: "I am alive, and this is what I am running."
    ///
    /// `running_version = None` is IDLE — the pod is up and correctly running
    /// nothing because no version is active. That case is the whole reason this
    /// exists: idle pods stay up, so without a beat from them core-api cannot
    /// tell "never deployed" from "deployed and correctly dormant".
    ///
    /// Deliberately separate from [`RegistryClient::report_running_version`],
    /// which carries position marks and fires once per version change. Beating
    /// on that call would re-stamp marks every interval and corrupt the P&L
    /// attribution it exists to protect.
    async fn heartbeat(
        &self,
        id: &str,
        running_version: Option<i32>,
        ts_ns: i64,
    ) -> Result<(), CoreApiError>;

    /// The kill switch's stored state for `(id, version)` (#86). Absent state is
    /// `peak_equity: None, halted: false` -- a version that has not traded.
    async fn risk_state(&self, id: &str, version: i32) -> Result<RiskState, CoreApiError>;

    /// Report a new peak equity. core-api only ever raises the stored peak.
    async fn record_peak(
        &self,
        id: &str,
        version: i32,
        peak: rust_decimal::Decimal,
    ) -> Result<(), CoreApiError>;

    /// Report that a kill switch halted this version. The first halt is kept.
    async fn record_halt(
        &self,
        id: &str,
        version: i32,
        ts_ns: i64,
        reason: &str,
    ) -> Result<(), CoreApiError>;
}

/// The kill switch's durable state for one version (#86).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskState {
    pub peak_equity: Option<rust_decimal::Decimal>,
    pub halted: bool,
}

#[derive(serde::Deserialize)]
struct RiskStateView {
    peak_equity: Option<String>,
    halted_at_ns: Option<i64>,
}

#[derive(Clone)]
pub struct HttpRegistryClient {
    http: reqwest::Client,
    base_url: String,
    bearer_token: String,
}

impl HttpRegistryClient {
    pub fn new(base_url: String, bearer_token: String) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url,
            bearer_token,
        }
    }

    async fn get_text(&self, path: &str) -> Result<String, CoreApiError> {
        let url = format!("{}{path}", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .get(&url)
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(CoreApiError::Status(status.as_u16(), text));
        }
        Ok(text)
    }
}

impl HttpRegistryClient {
    async fn post_json(&self, path: &str, body: &serde_json::Value) -> Result<(), CoreApiError> {
        let url = format!("{}{path}", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.bearer_token)
            .json(body)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreApiError::Status(status.as_u16(), text));
        }
        Ok(())
    }
}

impl RegistryClient for HttpRegistryClient {
    async fn active_version(&self, id: &str) -> Result<Option<i32>, CoreApiError> {
        let text = self.get_text(&format!("/strategies/{id}/active")).await?;
        let view: ActiveView =
            serde_json::from_str(&text).map_err(|e| CoreApiError::Parse(e.to_string()))?;
        Ok(view.version)
    }

    async fn spec_at(&self, id: &str, version: i32) -> Result<Option<String>, CoreApiError> {
        let text = self.get_text(&format!("/strategies/{id}")).await?;
        let rows: Vec<StrategyRowView> =
            serde_json::from_str(&text).map_err(|e| CoreApiError::Parse(e.to_string()))?;
        Ok(rows
            .into_iter()
            .find(|r| r.version == version)
            .map(|r| r.spec.to_string()))
    }

    async fn report_running_version(
        &self,
        id: &str,
        version: i32,
        ts_ns: i64,
        marks: &[(String, rust_decimal::Decimal, rust_decimal::Decimal)],
    ) -> Result<(), CoreApiError> {
        // Money as decimal STRINGS on the wire, never JSON numbers -- core-api
        // rejects a number outright rather than coercing it through a float.
        let body = serde_json::json!({
            "version": version,
            "ts_ns": ts_ns,
            "marks": marks
                .iter()
                .map(|(instrument_id, qty, mark_px)| serde_json::json!({
                    "instrument_id": instrument_id,
                    "qty": qty.to_string(),
                    "mark_px": mark_px.to_string(),
                }))
                .collect::<Vec<_>>(),
        });

        let url = format!(
            "{}/strategies/{id}/running-version",
            self.base_url.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.bearer_token)
            .json(&body)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreApiError::Status(status.as_u16(), text));
        }
        Ok(())
    }

    async fn heartbeat(
        &self,
        id: &str,
        running_version: Option<i32>,
        ts_ns: i64,
    ) -> Result<(), CoreApiError> {
        // `running_version` is serialized even when None -- an explicit null is
        // the IDLE signal, and omitting the field would make "idle" and
        // "malformed beat" indistinguishable on the wire.
        let body = serde_json::json!({
            "running_version": running_version,
            "ts_ns": ts_ns,
        });
        let url = format!(
            "{}/strategies/{id}/heartbeat",
            self.base_url.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.bearer_token)
            .json(&body)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(CoreApiError::Status(status.as_u16(), text));
        }
        Ok(())
    }

    async fn risk_state(&self, id: &str, version: i32) -> Result<RiskState, CoreApiError> {
        let text = self
            .get_text(&format!("/strategies/{id}/versions/{version}/risk-state"))
            .await?;
        let view: RiskStateView =
            serde_json::from_str(&text).map_err(|e| CoreApiError::Parse(e.to_string()))?;
        let peak_equity = match view.peak_equity {
            None => None,
            // Exact decimal parse: a peak that cannot be read is an error, never
            // a silently fresh start (that is the defect this fixes).
            Some(p) => Some(
                rust_decimal::Decimal::from_str_exact(&p)
                    .map_err(|e| CoreApiError::Parse(format!("peak_equity: {e}")))?,
            ),
        };
        Ok(RiskState {
            peak_equity,
            halted: view.halted_at_ns.is_some(),
        })
    }

    async fn record_peak(
        &self,
        id: &str,
        version: i32,
        peak: rust_decimal::Decimal,
    ) -> Result<(), CoreApiError> {
        // A decimal STRING, never a JSON number (principle 4).
        self.post_json(
            &format!("/strategies/{id}/versions/{version}/risk-state/peak"),
            &serde_json::json!({ "peak_equity": peak.to_string() }),
        )
        .await
    }

    async fn record_halt(
        &self,
        id: &str,
        version: i32,
        ts_ns: i64,
        reason: &str,
    ) -> Result<(), CoreApiError> {
        self.post_json(
            &format!("/strategies/{id}/versions/{version}/risk-state/halt"),
            &serde_json::json!({ "ts_ns": ts_ns, "reason": reason }),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::get, Json, Router};

    async fn spawn_stub(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    /// An active pointer and an idle strategy must be distinguishable, and
    /// NEITHER may be an error — bot-runtime treats `Err` as "core-api is
    /// unreachable", which at boot is fatal.
    #[tokio::test]
    async fn active_version_distinguishes_a_version_from_null() {
        let app = Router::new()
            .route(
                "/strategies/live/active",
                get(|| async { Json(serde_json::json!({ "id": "live", "version": 3 })) }),
            )
            .route(
                "/strategies/idle/active",
                get(|| async {
                    Json(serde_json::json!({ "id": "idle", "version": serde_json::Value::Null }))
                }),
            );
        let base = spawn_stub(app).await;
        let client = HttpRegistryClient::new(base, "t".into());

        assert_eq!(client.active_version("live").await.unwrap(), Some(3));
        assert_eq!(client.active_version("idle").await.unwrap(), None);
    }

    /// The spec body comes from the REGISTRY at the pointed-to version — never
    /// from a file alongside a version number, which would let the two drift.
    /// Picking the newest instead of the requested version is the specific bug
    /// this guards: the listing is ordered newest-first, so a `.first()` would
    /// look correct in every test where only one version exists.
    #[tokio::test]
    async fn spec_at_picks_the_requested_version_not_the_newest() {
        let app = Router::new().route(
            "/strategies/r",
            get(|| async {
                Json(serde_json::json!([
                    { "id": "r", "version": 3, "spec": {"id": "r", "marker": "v3"},
                      "status": "approved", "created_at": "2026-08-04T00:00:00Z" },
                    { "id": "r", "version": 2, "spec": {"id": "r", "marker": "v2"},
                      "status": "approved", "created_at": "2026-08-03T00:00:00Z" }
                ]))
            }),
        );
        let base = spawn_stub(app).await;
        let client = HttpRegistryClient::new(base, "t".into());

        let v2 = client
            .spec_at("r", 2)
            .await
            .unwrap()
            .expect("version 2 is listed");
        assert!(
            v2.contains("v2") && !v2.contains("v3"),
            "must return v2's spec, not the newest: got {v2}"
        );

        assert_eq!(
            client.spec_at("r", 99).await.unwrap(),
            None,
            "a version the registry does not list is None, not the nearest match"
        );
    }

    /// A non-2xx is an error, not a silent `None`. At boot this is fatal on
    /// purpose: booting "idle" because core-api happened to be down would be
    /// indistinguishable from a deliberate deactivation, and the pod would sit
    /// there trading nothing while its pointer said otherwise.
    #[tokio::test]
    async fn a_non_2xx_is_an_error_not_an_absent_pointer() {
        let app = Router::new().route(
            "/strategies/x/active",
            get(|| async { (axum::http::StatusCode::BAD_GATEWAY, "core-api down") }),
        );
        let base = spawn_stub(app).await;
        let client = HttpRegistryClient::new(base, "t".into());

        let err = client.active_version("x").await.unwrap_err();
        assert!(
            matches!(err, CoreApiError::Status(502, _)),
            "got {err:?}, expected a 502 surfaced as an error"
        );
    }

    /// The bearer token is sent: `GET /strategies/{id}/active` sits behind
    /// core-api's `require_auth`, so an unauthenticated poll would 401 forever
    /// and the bot would never see an activation.
    #[tokio::test]
    async fn the_service_token_is_sent_on_registry_reads() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let saw = Arc::new(AtomicBool::new(false));
        let saw2 = saw.clone();
        let app = Router::new().route(
            "/strategies/x/active",
            get(move |req: axum::extract::Request| {
                let saw = saw2.clone();
                async move {
                    let ok = req
                        .headers()
                        .get("authorization")
                        .map(|v| v == "Bearer bot-token")
                        .unwrap_or(false);
                    saw.store(ok, Ordering::SeqCst);
                    Json(serde_json::json!({ "id": "x", "version": 1 }))
                }
            }),
        );
        let base = spawn_stub(app).await;
        let client = HttpRegistryClient::new(base, "bot-token".into());

        client.active_version("x").await.unwrap();
        assert!(saw.load(Ordering::SeqCst), "bearer token must be presented");
    }
}
