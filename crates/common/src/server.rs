//! The standard service runtime: one call boots telemetry, metrics, the clock
//! monitor, and an HTTP server exposing `/healthz`, `/readyz`, and `/metrics`.
use std::sync::Arc;

use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::get, Json, Router};
use metrics_exporter_prometheus::PrometheusHandle;
use serde::Serialize;

use crate::clock::{ClockMonitor, ClockStatus};
use crate::deferred::{BootGate, BootStatus};

#[derive(Clone)]
struct AppState {
    service: &'static str,
    version: &'static str,
    prom: PrometheusHandle,
    clock: Arc<ClockMonitor>,
    gate: Arc<BootGate>,
}

#[derive(Serialize)]
struct Health {
    service: &'static str,
    version: &'static str,
    status: &'static str,
    clock: ClockStatus,
}

/// Boot a service with no service-specific routes (phase 0: an empty binary
/// that boots, logs, and serves health/metrics).
pub async fn run(service: &'static str) -> anyhow::Result<()> {
    run_service(service, Router::new()).await
}

/// Boot the standard runtime and merge `extra` service routes. Blocks until the
/// server exits.
pub async fn run_service(service: &'static str, extra: Router) -> anyhow::Result<()> {
    crate::telemetry::init();
    let app = health_router(service)?.merge(extra);

    let addr = crate::config::bind_addr();
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let version = env!("CARGO_PKG_VERSION");
    tracing::info!(service, version, %addr, "service listening");
    axum::serve(listener, app.into_make_service()).await?;
    Ok(())
}

/// Boot the standard runtime **before** the service's dependencies, and mount
/// the service's routes whenever `boot` finishes.
///
/// The order is the entire point of O-3a: the health router is built, the
/// listener is bound, and only then is `boot` spawned. `/healthz` therefore
/// answers 200 for the whole of a retry that may last minutes, so the retry is
/// free to last minutes — under [`run_service`] the same wait was killed by the
/// liveness probe at ~33 seconds and had to be capped at 15.
///
/// `boot` returning `Err` is for failures waiting cannot repair, such as a
/// failed migration. The process stays up and health-only, never reports ready,
/// and nags every five minutes; that is the one case still needing a restart.
pub async fn run_service_deferred<F, Fut>(service: &'static str, boot: F) -> anyhow::Result<()>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = anyhow::Result<Router>> + Send + 'static,
{
    crate::telemetry::init();
    let gate = BootGate::booting(service);
    let app = health_router_gated(service, Arc::clone(&gate))?.merge(gate.fallback());

    let addr = crate::config::bind_addr();
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let version = env!("CARGO_PKG_VERSION");
    tracing::info!(service, version, %addr, "service listening; health served while booting");

    // Spawned only after the bind above. Reordering these two is the bug this
    // whole change exists to remove; `tests/deferred_boot_it.rs` fails if it
    // ever comes back.
    tokio::spawn({
        let gate = Arc::clone(&gate);
        async move {
            match boot().await {
                Ok(routes) => {
                    gate.mount(routes);
                    tracing::info!(service, "routes mounted; service is ready");
                }
                Err(err) => {
                    let error = format!("{err:#}");
                    tracing::error!(service, error = %error, "boot failed; serving health only");
                    gate.fail();
                    crate::deferred::nag_boot_failed(service, error);
                }
            }
        }
    });

    axum::serve(listener, app.into_make_service()).await?;
    Ok(())
}

/// Build the `/healthz` + `/readyz` + `/metrics` router for `service`,
/// **without** binding a listener or blocking. `run_service` uses this
/// internally so the route-wiring lives in one place; a process that owns its
/// own listener and event loop (e.g. web-ui's Dioxus fullstack server, which
/// binds via `dioxus_server::serve` rather than `axum::serve`) can call this
/// directly and `.merge()` the result into its own `Router` so both the
/// platform health routes and the app's own routes are served on one socket.
///
/// Installs the process-global Prometheus recorder and spawns the clock
/// monitor as a side effect — call this at most once per process (same
/// constraint `run_service` already had).
pub fn health_router(service: &'static str) -> anyhow::Result<Router> {
    // Nothing deferred: ready from the first request, exactly as before.
    health_router_gated(service, BootGate::ready(service))
}

/// [`health_router`], with the readiness of a service whose real routes are
/// still being built wired to `gate`. Private: `run_service_deferred` is the
/// only caller that has a gate to pass.
fn health_router_gated(service: &'static str, gate: Arc<BootGate>) -> anyhow::Result<Router> {
    let prom = crate::prom::install()?;
    let clock = ClockMonitor::spawn();
    metrics::describe_gauge!("service_up", "1 while the service process is running");
    metrics::describe_gauge!(
        "service_degraded",
        "1 while a service booted degraded and needs a restart to recover"
    );
    metrics::describe_gauge!(
        "service_waiting_for_dependency",
        "1 while a service is still waiting for a startup dependency"
    );
    metrics::gauge!("service_up", "service" => service).set(1.0);
    let version = env!("CARGO_PKG_VERSION");
    let state = AppState {
        service,
        version,
        prom,
        clock,
        gate,
    };

    Ok(Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics))
        .with_state(state))
}

/// Liveness: 200 while the process serves. Body carries clock detail.
async fn healthz(State(s): State<AppState>) -> impl IntoResponse {
    Json(Health {
        service: s.service,
        version: s.version,
        status: "ok",
        clock: s.clock.status(),
    })
}

/// Readiness: 503 until the deferred routes are mounted, and on clock skew, so
/// k8s stops routing to a mis-timed pod — or to one that would answer 404 for
/// routes it has not built yet. That 404 is the symptom that made O-3 read as
/// "invalid username, password, or code" on the login screen.
async fn readyz(State(s): State<AppState>) -> impl IntoResponse {
    let (code, status) = match s.gate.status() {
        BootStatus::Waiting => (StatusCode::SERVICE_UNAVAILABLE, "waiting_for_dependency"),
        BootStatus::Failed => (StatusCode::SERVICE_UNAVAILABLE, "boot_failed"),
        BootStatus::Mounted if !s.clock.ready() => (StatusCode::SERVICE_UNAVAILABLE, "clock_skew"),
        BootStatus::Mounted => (StatusCode::OK, "ready"),
    };
    let body = Health {
        service: s.service,
        version: s.version,
        status,
        clock: s.clock.status(),
    };
    (code, Json(body))
}

async fn metrics(State(s): State<AppState>) -> impl IntoResponse {
    s.prom.render()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    // A single test: `health_router` installs the process-global Prometheus
    // recorder (`metrics::set_boxed_recorder`, called at most once per
    // process), so exercising it more than once in this test binary would
    // make the second call fail on an already-installed recorder. Everything
    // about the gate that does NOT need the recorder is tested in
    // `crate::deferred` instead.
    #[tokio::test]
    async fn health_is_served_while_booting_and_readiness_waits_for_the_mount() {
        let gate = crate::deferred::BootGate::booting("test-service");
        let app = health_router_gated("test-service", Arc::clone(&gate))
            .expect("install prometheus recorder")
            .merge(gate.fallback());

        // Booting: liveness is already satisfied — this is the property the
        // kubelet kills the container for lacking — but readiness is not.
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "liveness must pass while booting"
        );

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/readyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["status"], "waiting_for_dependency");

        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/app").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

        // Mounted: readiness flips and the app route works, same process.
        gate.mount(Router::new().route("/app", get(|| async { "hi" })));

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/readyz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = app
            .oneshot(Request::builder().uri("/app").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
}
