//! `RegistryClient`: the trait `promote::run` submits through, plus its
//! live HTTP implementation. Mirrors `bot-runtime`'s `HttpCoreApiClient`
//! (`services/bot-runtime/src/core_api_client.rs`): `reqwest::Client`,
//! `base_url`, `.bearer_auth(token)`. `register` POSTs the RAW spec JSON
//! (via `spec_to_json` — `AnySpec` itself has no `Serialize` derive, only
//! its inner `StrategySpec`/`StrategySpecV2` do), matching core-api's
//! `POST /strategies`, which accepts a raw `AnySpec` JSON body
//! (`services/core-api/src/strategy_registry/http.rs::register`).

use contracts::factory_run::FactoryRun;
use contracts::spec::AnySpec;
use promotion::report::PromotionReport;
use serde::Deserialize;
use std::time::Duration;

use crate::pipeline::stages::spec_to_json;

/// `strategies.status` as read off the registry's JSON response —
/// `services/core-api/src/strategy_registry/db.rs::StrategyStatus`'s exact
/// `#[serde(rename_all = "snake_case")]` wire shape, redefined locally so
/// `agent-runner` never links `core-api` as a production dependency (only
/// as a dev-dependency, for the Postgres-gated integration test).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteStatus {
    Candidate,
    Approved,
    Rejected,
    Retired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub id: String,
    pub version: i32,
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("http: {0}")]
    Http(#[from] reqwest::Error),
    #[error("registry returned {0}: {1}")]
    Status(u16, String),
    #[error("serializing spec: {0}")]
    SerializeSpec(String),
    #[error("parsing registry response: {0}")]
    Parse(String),
}

/// The one path `promote::run` submits through — a trait so orchestration
/// tests inject `FakeRegistryClient` without touching the network, exactly
/// like `bot_runtime::CoreApiClient`.
#[allow(async_fn_in_trait)]
pub trait RegistryClient {
    /// `POST /strategies` — registers (or re-registers, bumping the
    /// version) `spec`, returning its assigned `(id, version)`.
    async fn register(&self, spec: &AnySpec) -> Result<Registered, RegistryError>;
    /// `POST /strategies/{id}/versions/{version}/promotion` — records
    /// `report` and returns the strategy's new status.
    async fn submit_promotion(
        &self,
        id: &str,
        version: i32,
        report: &PromotionReport,
    ) -> Result<RemoteStatus, RegistryError>;

    /// `GET /strategies/{id}/promotions` — why the most recent version of this
    /// lineage was rejected, as sentences the architect can act on.
    ///
    /// **This closes the factory's feedback loop.** Every cycle authors a
    /// FRESH spec under the lineage id, and nothing carried the gate's reasons
    /// from version N into version N+1: the only feedback in the pipeline was
    /// the risk critic's, inside a single cycle. That made the factory a
    /// memoryless search — 415 rejections and no passes under honest terms as
    /// of 2026-08-16, every rejection's reason recorded in the database and
    /// read by nobody.
    ///
    /// Empty is a legitimate answer (a new lineage, or a registry that cannot
    /// be reached) and must never fail a cycle: the pipeline then runs exactly
    /// as it did before, blind.
    async fn prior_rejection_reasons(&self, id: &str) -> Vec<String>;

    /// `GET /strategies/{id}` — when this lineage's newest version was
    /// registered, `None` for a lineage never registered. Unlike the reasons
    /// above, a failed read is an error: the scheduler must not take "could
    /// not tell" for "never".
    async fn last_version_at_ns(&self, id: &str) -> Result<Option<i64>, RegistryError>;

    /// `POST /factory/runs` — the record of one scheduled run. Repeating it
    /// is safe: core-api stores a run once.
    async fn record_run(&self, run: &FactoryRun) -> Result<(), RegistryError>;
}

/// One stored version — only what the scheduler reads.
#[derive(Deserialize)]
struct VersionRowView {
    created_at: chrono::DateTime<chrono::Utc>,
}

/// One promotion row as the registry returns it — only the fields the feedback
/// loop reads.
#[derive(Deserialize)]
struct PromotionRowView {
    version: i32,
    report: serde_json::Value,
}

/// Render a stored promotion into reasons an architect can act on.
///
/// Reads `report->'violations'`, which since `F-4` is one shape: serde's
/// externally-tagged objects, e.g.
/// `{"TooFewTrades": {"recomputed": 6, "min": 10, "enforce": true}}`. Rows
/// written before that fix hold Debug strings; those pass through verbatim
/// rather than being dropped, because a reason in an awkward shape still tells
/// the model more than silence does.
fn reasons_from_report(version: i32, report: &serde_json::Value) -> Vec<String> {
    let Some(violations) = report.get("violations").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    violations
        .iter()
        .map(|v| match v {
            serde_json::Value::String(s) => format!("v{version} was rejected: {s}"),
            serde_json::Value::Object(map) => match map.iter().next() {
                Some((kind, detail)) => {
                    format!("v{version} was rejected for {kind}: {detail}")
                }
                None => format!("v{version} was rejected for an unnamed reason"),
            },
            other => format!("v{version} was rejected: {other}"),
        })
        .collect()
}

#[derive(Deserialize)]
struct RegisterResponse {
    id: String,
    version: i32,
}

#[derive(Deserialize)]
struct PromotionResponse {
    status: RemoteStatus,
}

#[derive(Clone)]
pub struct HttpRegistryClient {
    http: reqwest::Client,
    base_url: String,
    bearer_token: String,
}

/// Default whole-request bound when `REGISTRY_HTTP_TIMEOUT_SECS` is unset.
/// `submit_promotion` waits for core-api's OWN backtest, which is bounded by
/// `PROMOTION_BACKTEST_BUDGET_MS` (240s in the base overlay), so this must sit
/// comfortably above that budget or every slow-but-honest verification would
/// be cut off here instead of being recorded there.
pub const DEFAULT_REGISTRY_TIMEOUT_SECS: u64 = 600;
/// Between tries of a run record: long enough together for core-api to restart.
const RECORD_RETRY_WAITS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(10),
    Duration::from_secs(30),
];
/// Default connect bound when `REGISTRY_HTTP_CONNECT_TIMEOUT_SECS` is unset.
pub const DEFAULT_REGISTRY_CONNECT_TIMEOUT_SECS: u64 = 10;

impl HttpRegistryClient {
    /// Bounds from `REGISTRY_HTTP_TIMEOUT_SECS` and
    /// `REGISTRY_HTTP_CONNECT_TIMEOUT_SECS`. Before #102 this was a bare
    /// `reqwest::Client::new()`: no timeout, so a core-api that accepted the
    /// connection and never answered hung the factory schedule forever.
    pub fn new(base_url: String, bearer_token: String) -> Self {
        Self::with_timeouts(
            base_url,
            bearer_token,
            Duration::from_secs(common::config::env_parse(
                "REGISTRY_HTTP_TIMEOUT_SECS",
                DEFAULT_REGISTRY_TIMEOUT_SECS,
            )),
            Duration::from_secs(common::config::env_parse(
                "REGISTRY_HTTP_CONNECT_TIMEOUT_SECS",
                DEFAULT_REGISTRY_CONNECT_TIMEOUT_SECS,
            )),
        )
    }

    pub fn with_timeouts(
        base_url: String,
        bearer_token: String,
        request: Duration,
        connect: Duration,
    ) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(request)
                .connect_timeout(connect)
                .build()
                .expect("reqwest::Client::builder with only timeouts set never fails"),
            base_url,
            bearer_token,
        }
    }
}

async fn parse_or_status<T: serde::de::DeserializeOwned>(
    resp: reqwest::Response,
) -> Result<T, RegistryError> {
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        return Err(RegistryError::Status(status.as_u16(), text));
    }
    serde_json::from_str(&text).map_err(|e| RegistryError::Parse(e.to_string()))
}

impl RegistryClient for HttpRegistryClient {
    async fn record_run(&self, run: &FactoryRun) -> Result<(), RegistryError> {
        let url = format!("{}/factory/runs", self.base_url.trim_end_matches('/'));
        // A run is paid for and its record is made once, so an answer lost to
        // a core-api restart is asked for again. A refusal (4xx) is not.
        let mut waits = RECORD_RETRY_WAITS.iter();
        loop {
            let sent = async {
                let resp = self
                    .http
                    .post(&url)
                    .bearer_auth(&self.bearer_token)
                    .json(run)
                    .send()
                    .await?;
                parse_or_status::<serde_json::Value>(resp).await
            }
            .await;
            match sent {
                Ok(_) => return Ok(()),
                Err(e @ RegistryError::Status(400..=499, _)) => return Err(e),
                Err(e) => match waits.next() {
                    Some(wait) => tokio::time::sleep(*wait).await,
                    None => return Err(e),
                },
            }
        }
    }

    async fn register(&self, spec: &AnySpec) -> Result<Registered, RegistryError> {
        let spec_json =
            spec_to_json(spec).map_err(|e| RegistryError::SerializeSpec(e.to_string()))?;
        let url = format!("{}/strategies", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.bearer_token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(spec_json)
            .send()
            .await?;
        let parsed: RegisterResponse = parse_or_status(resp).await?;
        Ok(Registered {
            id: parsed.id,
            version: parsed.version,
        })
    }

    async fn prior_rejection_reasons(&self, id: &str) -> Vec<String> {
        let url = format!(
            "{}/strategies/{}/promotions",
            self.base_url.trim_end_matches('/'),
            id
        );
        // Every failure here is non-fatal by design: a cycle that cannot read
        // its own history is the cycle we used to run every time, and losing
        // the brief over it would be the worse trade.
        let rows: Vec<PromotionRowView> = match self
            .http
            .get(&url)
            .bearer_auth(&self.bearer_token)
            .send()
            .await
        {
            Ok(resp) => match parse_or_status(resp).await {
                Ok(rows) => rows,
                Err(e) => {
                    tracing::warn!(id, error = %e, "reading prior rejections; proceeding blind");
                    return Vec::new();
                }
            },
            Err(e) => {
                tracing::warn!(id, error = %e, "reading prior rejections; proceeding blind");
                return Vec::new();
            }
        };
        // Newest first from the registry. Only the most recent version's
        // reasons are worth acting on: older ones describe specs that no
        // longer exist, because every cycle authors a fresh one.
        rows.first()
            .map(|r| reasons_from_report(r.version, &r.report))
            .unwrap_or_default()
    }

    async fn last_version_at_ns(&self, id: &str) -> Result<Option<i64>, RegistryError> {
        let url = format!("{}/strategies/{}", self.base_url.trim_end_matches('/'), id);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(&self.bearer_token)
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let rows: Vec<VersionRowView> = parse_or_status(resp).await?;
        Ok(rows
            .iter()
            .filter_map(|r| r.created_at.timestamp_nanos_opt())
            .max())
    }

    async fn submit_promotion(
        &self,
        id: &str,
        version: i32,
        report: &PromotionReport,
    ) -> Result<RemoteStatus, RegistryError> {
        let url = format!(
            "{}/strategies/{id}/versions/{version}/promotion",
            self.base_url.trim_end_matches('/')
        );
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.bearer_token)
            .json(report)
            .send()
            .await?;
        let parsed: PromotionResponse = parse_or_status(resp).await?;
        Ok(parsed.status)
    }
}

/// Every call `FakeRegistryClient` observed, capturing exact args — the
/// slice-P `CapturingProvider` pattern, generalized to the registry.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FakeCall {
    Register(AnySpec),
    SubmitPromotion {
        id: String,
        version: i32,
        report: PromotionReport,
    },
}

/// Test-only capturing fake: records every call so orchestration tests can
/// assert both THAT a call happened and the exact args it carried, with no
/// network. `pub(crate)` (not `#[cfg(test)]`-nested inside a private `mod
/// tests`) so `promote::run`'s own test module can use it too.
#[cfg(test)]
pub(crate) struct FakeRegistryClient {
    pub(crate) calls: std::sync::Arc<std::sync::Mutex<Vec<FakeCall>>>,
    registered: Registered,
    status: RemoteStatus,
    last_versions: std::sync::Mutex<std::collections::VecDeque<Result<Option<i64>, RegistryError>>>,
    /// What `record_run` was given.
    pub(crate) runs: std::sync::Arc<std::sync::Mutex<Vec<FactoryRun>>>,
}

#[cfg(test)]
impl FakeRegistryClient {
    pub(crate) fn new(registered: Registered, status: RemoteStatus) -> Self {
        Self {
            calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            registered,
            status,
            last_versions: Default::default(),
            runs: Default::default(),
        }
    }

    /// `last_version_at_ns`'s answers, in order; then "never registered".
    pub(crate) fn with_last_versions(
        self,
        answers: Vec<Result<Option<i64>, RegistryError>>,
    ) -> Self {
        *self.last_versions.lock().unwrap() = answers.into();
        self
    }
}

#[cfg(test)]
impl RegistryClient for FakeRegistryClient {
    async fn register(&self, spec: &AnySpec) -> Result<Registered, RegistryError> {
        self.calls
            .lock()
            .unwrap()
            .push(FakeCall::Register(spec.clone()));
        Ok(self.registered.clone())
    }

    async fn record_run(&self, run: &FactoryRun) -> Result<(), RegistryError> {
        self.runs.lock().unwrap().push(run.clone());
        Ok(())
    }

    async fn prior_rejection_reasons(&self, _id: &str) -> Vec<String> {
        // The fake has no history. Orchestration tests that care about the
        // feedback loop drive `reasons_from_report` directly.
        Vec::new()
    }

    async fn last_version_at_ns(&self, _id: &str) -> Result<Option<i64>, RegistryError> {
        self.last_versions
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(None))
    }

    async fn submit_promotion(
        &self,
        id: &str,
        version: i32,
        report: &PromotionReport,
    ) -> Result<RemoteStatus, RegistryError> {
        self.calls.lock().unwrap().push(FakeCall::SubmitPromotion {
            id: id.to_string(),
            version,
            report: report.clone(),
        });
        Ok(self.status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{extract::Request, routing::post, Json, Router};
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule, Signal, Sizing,
        SpecAssetClass, StrategySpec, Timeframe, Universe, UniverseStatic,
    };
    use promotion::check::{GateReport, Verdict};
    use promotion::geometry::RecomputedMetrics;
    use promotion::report::BacktestSummary;
    use rust_decimal::Decimal;
    use std::sync::{Arc, Mutex};

    async fn spawn_stub(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    fn v1_spec() -> AnySpec {
        AnySpec::V1(StrategySpec {
            spec_version: "0.1".to_string(),
            id: "registry-client-test".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![Signal::SmaCross {
                id: "fast_slow".to_string(),
                fast: 2,
                slow: 3,
            }],
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: Exit {
                stop_loss_pct: 4.0,
                take_profit_pct: Some(6.0),
                trailing_stop_pct: None,
                time_stop_bars: None,
                atr: None,
            },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.25,
                daily_loss_kill_pct: 5.0,
                max_drawdown_kill_pct: 25.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                sessions: Default::default(),
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        })
    }

    fn fixture_report(spec_id: &str) -> PromotionReport {
        PromotionReport {
            spec_id: spec_id.to_string(),
            version: None,
            backtest: BacktestSummary {
                sharpe: Decimal::ONE,
                max_drawdown_pct: Decimal::ZERO,
                exits: Default::default(),
                total_return_pct: Decimal::from(10),
                num_trades: 1,
            },
            gate: GateReport {
                recomputed: RecomputedMetrics {
                    risk_reward: Some(Decimal::new(15, 1)),
                    max_loss_per_position_pct: Some(Decimal::ONE),
                    gross_exposure_fraction: Some(Decimal::new(125, 2)),
                    max_gross_exposure_cap: Decimal::new(125, 2),
                    daily_loss_kill_pct: Decimal::from(5),
                    max_drawdown_kill_pct: Decimal::from(25),
                    dca_exposure_usd: None,
                },
                stated: None,
                violations: vec![],
                verdict: Verdict::Pass,
            },
        }
    }

    #[tokio::test]
    async fn register_posts_the_spec_json_with_bearer_auth_and_parses_id_version() {
        let seen_body = Arc::new(Mutex::new(String::new()));
        let seen_auth: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let (body_slot, auth_slot) = (seen_body.clone(), seen_auth.clone());
        let app = Router::new().route(
            "/strategies",
            post(move |req: Request| {
                let (body_slot, auth_slot) = (body_slot.clone(), auth_slot.clone());
                async move {
                    if let Some(v) = req.headers().get("authorization") {
                        *auth_slot.lock().unwrap() = Some(v.to_str().unwrap().to_string());
                    }
                    let bytes = axum::body::to_bytes(req.into_body(), usize::MAX)
                        .await
                        .unwrap();
                    *body_slot.lock().unwrap() = String::from_utf8(bytes.to_vec()).unwrap();
                    (
                        axum::http::StatusCode::CREATED,
                        Json(
                            serde_json::json!({"id": "spec-1", "version": 1, "status": "candidate"}),
                        ),
                    )
                }
            }),
        );
        let base = spawn_stub(app).await;
        let client = HttpRegistryClient::new(base, "test-token".to_string());

        let registered = client.register(&v1_spec()).await.unwrap();

        assert_eq!(
            registered,
            Registered {
                id: "spec-1".to_string(),
                version: 1
            }
        );
        assert_eq!(
            seen_auth.lock().unwrap().as_deref(),
            Some("Bearer test-token")
        );
        assert!(seen_body
            .lock()
            .unwrap()
            .contains("\"id\":\"registry-client-test\""));
    }

    #[tokio::test]
    async fn submit_promotion_posts_to_the_versioned_path_and_parses_status() {
        let seen_path = Arc::new(Mutex::new(String::new()));
        let path_slot = seen_path.clone();
        let app = Router::new().route(
            "/strategies/{id}/versions/{version}/promotion",
            post(move |req: Request| {
                let path_slot = path_slot.clone();
                async move {
                    *path_slot.lock().unwrap() = req.uri().path().to_string();
                    Json(serde_json::json!({"id": "spec-1", "version": 2, "status": "approved"}))
                }
            }),
        );
        let base = spawn_stub(app).await;
        let client = HttpRegistryClient::new(base, "t".to_string());

        let report = fixture_report("spec-1");
        let status = client.submit_promotion("spec-1", 2, &report).await.unwrap();

        assert_eq!(status, RemoteStatus::Approved);
        assert_eq!(
            seen_path.lock().unwrap().as_str(),
            "/strategies/spec-1/versions/2/promotion"
        );
    }

    /// A core-api that accepts every connection and never writes a byte.
    async fn spawn_silent_server() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                held.push(sock);
            }
        });
        format!("http://{addr}")
    }

    /// #102: a stalled registry must fail the brief, not hang the schedule.
    /// Both the fatal call (`register`) and the non-fatal feedback read
    /// (`prior_rejection_reasons`, which must come back empty) are bounded.
    /// The outer 5s guard only turns a regression into a failure, not a hang.
    #[tokio::test]
    async fn a_stalled_registry_times_out_instead_of_hanging() {
        let base = spawn_silent_server().await;
        let client = HttpRegistryClient::with_timeouts(
            base,
            "t".to_string(),
            Duration::from_millis(300),
            Duration::from_secs(1),
        );
        let guard = Duration::from_secs(5);

        let err = tokio::time::timeout(guard, client.register(&v1_spec()))
            .await
            .expect("register() hung on a stalled registry: no HTTP timeout")
            .unwrap_err();
        assert!(
            matches!(&err, RegistryError::Http(e) if e.is_timeout()),
            "expected a timeout, got {err}"
        );

        let reasons = tokio::time::timeout(guard, client.prior_rejection_reasons("spec-1"))
            .await
            .expect("prior_rejection_reasons() hung on a stalled registry");
        assert!(reasons.is_empty());
    }

    #[tokio::test]
    async fn register_surfaces_a_non_success_status() {
        let app = Router::new().route(
            "/strategies",
            post(|| async { (axum::http::StatusCode::UNPROCESSABLE_ENTITY, "bad spec") }),
        );
        let base = spawn_stub(app).await;
        let client = HttpRegistryClient::new(base, "t".to_string());

        let err = client.register(&v1_spec()).await.unwrap_err();
        assert!(matches!(err, RegistryError::Status(422, _)));
    }

    #[tokio::test]
    async fn submit_promotion_surfaces_a_non_success_status() {
        let app = Router::new().route(
            "/strategies/{id}/versions/{version}/promotion",
            post(|| async { (axum::http::StatusCode::NOT_FOUND, "unknown strategy") }),
        );
        let base = spawn_stub(app).await;
        let client = HttpRegistryClient::new(base, "t".to_string());

        let report = fixture_report("spec-1");
        let err = client
            .submit_promotion("spec-1", 2, &report)
            .await
            .unwrap_err();
        assert!(matches!(err, RegistryError::Status(404, _)));
    }

    /// The shape `F-4` settled on: an externally-tagged object per violation.
    /// The architect gets the numbers, not just the name — "TooFewTrades" on
    /// its own does not say whether it missed by one trade or by ninety.
    #[test]
    fn structured_violations_become_reasons_with_their_numbers() {
        let report = serde_json::json!({
            "violations": [
                {"TooFewTrades": {"recomputed": 6, "min": 10, "enforce": true}},
                {"SharpeBelowMin": {"recomputed": "-3.7", "min": "0", "enforce": true}}
            ]
        });
        let reasons = reasons_from_report(7, &report);
        assert_eq!(reasons.len(), 2);
        assert!(reasons[0].starts_with("v7 was rejected for TooFewTrades:"));
        assert!(reasons[0].contains("\"recomputed\":6"), "{}", reasons[0]);
        assert!(reasons[1].contains("SharpeBelowMin"));
    }

    /// Rows written before `F-4` hold Debug text. They pass through rather
    /// than being dropped: a reason in an awkward shape still tells the model
    /// more than silence.
    #[test]
    fn legacy_string_violations_still_become_reasons() {
        let report = serde_json::json!({
            "violations": ["SharpeBelowMin { recomputed: -3.71, min: 0, enforce: true }"]
        });
        let reasons = reasons_from_report(3, &report);
        assert_eq!(reasons.len(), 1);
        assert!(reasons[0].contains("SharpeBelowMin"));
    }

    /// A clean report and a malformed one both yield nothing to say, and
    /// neither may produce a phantom reason — the architect acting on an
    /// invented rejection would be worse than acting on none.
    #[test]
    fn a_report_with_nothing_to_learn_yields_no_reasons() {
        assert!(reasons_from_report(1, &serde_json::json!({"violations": []})).is_empty());
        assert!(reasons_from_report(1, &serde_json::json!({})).is_empty());
        assert!(reasons_from_report(1, &serde_json::json!({"violations": "nope"})).is_empty());
    }

    /// The scheduler tells "never registered" from "could not tell": only a
    /// 404 is the first.
    #[tokio::test]
    async fn the_last_version_is_the_newest_and_only_a_404_means_never() {
        let app = Router::new()
            .route(
                "/strategies/spec-1",
                axum::routing::get(|| async {
                    Json(serde_json::json!([
                        {"id": "spec-1", "version": 2, "spec": {}, "status": "approved",
                         "created_at": "2026-12-22T15:51:58.550160Z"},
                        {"id": "spec-1", "version": 1, "spec": {}, "status": "rejected",
                         "created_at": "2026-12-21T01:43:59Z"}
                    ]))
                }),
            )
            .route(
                "/strategies/broken",
                axum::routing::get(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = HttpRegistryClient::new(format!("http://{addr}"), "t".into());

        let at = client.last_version_at_ns("spec-1").await.unwrap().unwrap();
        assert_eq!(at, 1_797_954_718_550_160_000);
        assert_eq!(client.last_version_at_ns("unknown").await.unwrap(), None);
        assert!(matches!(
            client.last_version_at_ns("broken").await,
            Err(RegistryError::Status(503, _))
        ));
    }

    /// A record lost to a restarting core-api is sent again; a refused one is
    /// not.
    #[tokio::test]
    async fn a_run_record_survives_a_core_api_restart_but_not_a_refusal() {
        use axum::http::StatusCode;
        use contracts::factory_run::FactoryOutcome;
        let run = FactoryRun {
            strategy_id: "s".into(),
            instrument_id: "SPY.US".into(),
            objective: "o".into(),
            started_at_ns: 1,
            finished_at_ns: 2,
            outcome: FactoryOutcome::DryRun,
            version: None,
            error: None,
            cost_usd: Decimal::ONE,
            calls: 1,
            fingerprint: None,
        };
        for (first, then, stored, tries) in [
            (
                StatusCode::SERVICE_UNAVAILABLE,
                StatusCode::CREATED,
                true,
                2,
            ),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                StatusCode::CREATED,
                false,
                1,
            ),
        ] {
            let seen = Arc::new(Mutex::new(Vec::<FactoryRun>::new()));
            let log = seen.clone();
            let app = Router::new().route(
                "/factory/runs",
                post(move |Json(r): Json<FactoryRun>| {
                    let mut seen = log.lock().unwrap();
                    seen.push(r);
                    let code = if seen.len() == 1 { first } else { then };
                    async move { (code, Json(serde_json::json!({}))) }
                }),
            );
            let client = HttpRegistryClient::new(spawn_stub(app).await, "t".into());
            assert_eq!(client.record_run(&run).await.is_ok(), stored);
            assert_eq!(*seen.lock().unwrap(), vec![run.clone(); tries]);
        }
    }
}
