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
    axum::serve(listener, app.into_make_service())
        .with_graceful_shutdown(shutdown_signal(service))
        .await?;
    // Returning from `axum::serve` means every in-flight *request* finished.
    // Detached work — protection on a fill, the reconcile sweep, a panic
    // flatten — answers to nobody's request, so it gets drained here.
    crate::shutdown::drain(service, crate::shutdown::drain_budget()).await;
    Ok(())
}

/// Resolves when the orchestrator asks this process to stop.
///
/// **Every service in this platform runs as PID 1** — the Dockerfile's
/// `ENTRYPOINT ["/usr/local/bin/service"]` execs the binary directly, with no
/// init shim. PID 1 does not get the kernel's default signal dispositions: a
/// signal with a default action and no installed handler is simply *dropped*.
/// So without this function SIGTERM did nothing at all. Kubernetes sent it, the
/// process carried on working, and 30 seconds later
/// (`terminationGracePeriodSeconds`) it was SIGKILLed mid-whatever.
///
/// That was not a theory. Rolling one bot runner on 2026-08-17 logged `Killing`
/// at 12:41:20 and scaled the replacement up at 12:41:50 — thirty seconds, to
/// the second, of a bot that had been told to stop still placing orders. Every
/// restart of every service paid it.
///
/// SIGINT is included so a local `cargo run` still stops on Ctrl-C once a
/// handler exists for its sibling.
///
/// This is a *prompt* shutdown, not a drain: axum stops accepting and lets
/// in-flight HTTP requests finish, but a spawned worker (bot-runtime's consumer
/// loop, say) is dropped when the process exits. That is no worse than the
/// SIGKILL it replaces — the same abruptness thirty seconds earlier, with thirty
/// fewer seconds of new work being started. Finishing an in-flight order
/// submission before exiting would be a real drain, and this is not that.
async fn shutdown_signal(service: &'static str) {
    use tokio::signal::unix::{signal, SignalKind};

    let mut term = match signal(SignalKind::terminate()) {
        Ok(s) => s,
        Err(e) => {
            // Never fatal: a service that cannot listen for SIGTERM should keep
            // serving. It just goes back to being killed the slow way.
            tracing::error!(service, error = %e, "cannot install SIGTERM handler");
            return std::future::pending().await;
        }
    };
    let mut int = match signal(SignalKind::interrupt()) {
        Ok(s) => s,
        Err(e) => {
            tracing::error!(service, error = %e, "cannot install SIGINT handler");
            return std::future::pending().await;
        }
    };
    let received = tokio::select! {
        _ = term.recv() => "SIGTERM",
        _ = int.recv() => "SIGINT",
    };
    // Set BEFORE the server is told to stop, so a loop checking `is_stopping`
    // has already stopped picking up new units by the time the drain begins.
    // The other order would let the drain wait on work started after the
    // signal, which is how a bounded drain becomes an unbounded one.
    crate::shutdown::begin();
    tracing::info!(
        service,
        signal = received,
        "shutdown signal received; stopping"
    );
}

/// Exit promptly on SIGTERM/SIGINT, for a process whose server this crate does
/// not own.
///
/// [`run_service`] installs shutdown *inside* `axum::serve`, which needs the
/// listener. web-ui has none to hand over: `dioxus_server::serve` binds its own,
/// owns the runtime, returns `!`, and exposes no shutdown hook — in release it
/// is a bare `axum::serve(listener, app).await.unwrap()`. Reimplementing it here
/// would work and would also delete the devtools hot-reload loop that
/// `dx serve` depends on for local development.
///
/// So instead: a dedicated thread with its own small runtime, waiting for a
/// signal, then `exit(0)`. Call it *before* handing control to the foreign
/// server.
///
/// **This does not drain.** Unlike [`run_service`], in-flight requests are cut
/// rather than allowed to finish. That is the deliberate trade: the alternative
/// for a PID 1 process with no handler is not a graceful exit, it is being
/// SIGKILLed thirty seconds later — see [`shutdown_signal`] for why PID 1 makes
/// the absence of a handler total rather than partial.
pub fn exit_on_shutdown_signal(service: &'static str) {
    let spawned = std::thread::Builder::new()
        .name("shutdown-signal".to_string())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    tracing::error!(service, error = %e, "no runtime for the signal thread");
                    return;
                }
            };
            // Parks forever if the handler could not be installed, which is
            // `shutdown_signal`'s documented failure mode: back to the slow kill.
            rt.block_on(async {
                shutdown_signal(service).await;
                // Idle for web-ui today, which submits nothing. Present anyway
                // so that a caller of this form does not silently lose the
                // drain that `run_service` callers get — the difference between
                // the two is the request draining, not this.
                crate::shutdown::drain(service, crate::shutdown::drain_budget()).await;
            });
            std::process::exit(0);
        });
    if let Err(e) = spawned {
        tracing::error!(service, error = %e, "cannot spawn the signal thread");
    }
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
    run_service_deferred_with(service, Router::new(), boot).await
}

/// [`run_service_deferred`], with `always` served from the first request in
/// every boot state: while booting, after the routes mount, and after a
/// failed boot. For routes that must exist whatever `boot` does, such as a
/// liveness answer a kubelet probes (the gated `/readyz` says *not ready*
/// while booting or failed; a probe that gets 404 instead restarts the pod,
/// which turns "health only" into a crash loop). `boot`'s own routes still
/// mount only on success.
pub async fn run_service_deferred_with<F, Fut>(
    service: &'static str,
    always: Router,
    boot: F,
) -> anyhow::Result<()>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = anyhow::Result<Router>> + Send + 'static,
{
    crate::telemetry::init();
    let gate = BootGate::booting(service);
    let app = health_router_gated(service, Arc::clone(&gate))?
        .merge(always)
        .merge(gate.fallback());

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

    axum::serve(listener, app.into_make_service())
        .with_graceful_shutdown(shutdown_signal(service))
        .await?;
    // Returning from `axum::serve` means every in-flight *request* finished.
    // Detached work — protection on a fill, the reconcile sweep, a panic
    // flatten — answers to nobody's request, so it gets drained here.
    crate::shutdown::drain(service, crate::shutdown::drain_budget()).await;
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
