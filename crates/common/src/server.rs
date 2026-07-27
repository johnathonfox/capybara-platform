//! The standard service runtime: one call boots telemetry, metrics, the clock
//! monitor, and an HTTP server exposing `/healthz`, `/readyz`, and `/metrics`.
use std::sync::Arc;

use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::get, Json, Router};
use metrics_exporter_prometheus::PrometheusHandle;
use serde::Serialize;

use crate::clock::{ClockMonitor, ClockStatus};

#[derive(Clone)]
struct AppState {
    service: &'static str,
    version: &'static str,
    prom: PrometheusHandle,
    clock: Arc<ClockMonitor>,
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
    let prom = crate::prom::install()?;
    let clock = ClockMonitor::spawn();
    metrics::describe_gauge!("service_up", "1 while the service process is running");
    metrics::gauge!("service_up", "service" => service).set(1.0);
    let version = env!("CARGO_PKG_VERSION");
    let state = AppState {
        service,
        version,
        prom,
        clock,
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

/// Readiness: 503 on clock skew so k8s stops routing to a mis-timed pod.
async fn readyz(State(s): State<AppState>) -> impl IntoResponse {
    let ready = s.clock.ready();
    let code = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let body = Health {
        service: s.service,
        version: s.version,
        status: if ready { "ready" } else { "clock_skew" },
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
    // make the second call fail on an already-installed recorder.
    #[tokio::test]
    async fn health_router_serves_health_routes_and_merges_with_caller_routes() {
        let extra = Router::new().route("/app", get(|| async { "hi" }));
        let app = health_router("test-service")
            .expect("install prometheus recorder")
            .merge(extra);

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
        assert_eq!(resp.status(), StatusCode::OK);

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
