//! Serving `/healthz` before the dependency connect, and mounting the real
//! router once the dependency arrives.
//!
//! **O-3a.** `O-3` taught core-api and the gateway to retry a failed dependency
//! connect instead of degrading for good, but the retry ran *before* the
//! listener existed — so nothing answered `/healthz` while it waited, and the
//! kubelet killed the container about 33 seconds in. The budget therefore had
//! to be smaller than a liveness probe (15s), which meant a dependency slower
//! than that still cost the process its routes for its whole life, and cost a
//! human a `kubectl rollout restart`.
//!
//! Inverting the order removes the constraint rather than tuning it. The
//! listener binds first, the health routes answer immediately, and the routes
//! that need the dependency are mounted here whenever it shows up — a minute
//! later, or an hour. `Router` is cheap to clone (it is `Arc`-backed), so the
//! swap is a write to one `RwLock`, and every subsequent request is handed to
//! the mounted router by `ServiceExt::oneshot`.
//!
//! The lock is never held across an `await`: the router is cloned out, the
//! guard is dropped, and only then is the delegate polled.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde::Serialize;
use tower::ServiceExt;

/// Interval between reminders that a service is not fully up. Shared by the
/// still-waiting nag in [`crate::startup`] and the boot-failed nag below.
///
/// "Says so exactly once, at boot, in a log nobody is tailing" was half of why
/// O-3 went unnoticed for hours.
pub const NAG_INTERVAL: Duration = Duration::from_secs(300);

/// What `/readyz` should say about the deferred routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootStatus {
    /// Boot is still running: the dependency has not arrived yet.
    Waiting,
    /// The real router is mounted and serving.
    Mounted,
    /// Boot returned an error that waiting cannot repair.
    Failed,
}

enum Phase {
    Booting,
    Mounted(Router),
    Failed,
}

/// Holds the routes that are not available yet, and answers for them until
/// they are.
///
/// Transitions are one-way out of `Booting`, and
/// [`crate::server::run_service_deferred`] makes exactly one of them exactly
/// once.
pub struct BootGate {
    service: &'static str,
    phase: RwLock<Phase>,
}

#[derive(Serialize)]
struct Unavailable {
    service: &'static str,
    status: &'static str,
}

impl BootGate {
    /// A gate for a service whose routes are still being built.
    pub fn booting(service: &'static str) -> Arc<Self> {
        Arc::new(Self {
            service,
            phase: RwLock::new(Phase::Booting),
        })
    }

    /// A gate for a service with nothing deferred — ready from the first
    /// request. `health_router` uses this, so the six services that do not wait
    /// on a dependency are unaffected by any of this.
    pub fn ready(service: &'static str) -> Arc<Self> {
        Arc::new(Self {
            service,
            phase: RwLock::new(Phase::Mounted(Router::new())),
        })
    }

    /// Hand over the real routes. Everything that is not a health route is
    /// served by them from the next request onward.
    pub fn mount(&self, routes: Router) {
        *self.phase.write().expect("boot gate lock poisoned") = Phase::Mounted(routes);
    }

    /// Boot failed for a reason waiting cannot repair (a migration, a bad
    /// schema). The process stays up and keeps answering `/healthz` — it is
    /// deliberately allowed to boot degraded rather than crash — but it never
    /// reports ready, so it leaves the Service and cannot be sent a request it
    /// has no route for.
    pub fn fail(&self) {
        *self.phase.write().expect("boot gate lock poisoned") = Phase::Failed;
    }

    pub fn status(&self) -> BootStatus {
        match &*self.phase.read().expect("boot gate lock poisoned") {
            Phase::Booting => BootStatus::Waiting,
            Phase::Mounted(_) => BootStatus::Mounted,
            Phase::Failed => BootStatus::Failed,
        }
    }

    /// The mounted router, cloned so the lock is released before it is used.
    fn mounted_router(&self) -> Option<Router> {
        match &*self.phase.read().expect("boot gate lock poisoned") {
            Phase::Mounted(router) => Some(router.clone()),
            Phase::Booting | Phase::Failed => None,
        }
    }

    fn unavailable(&self) -> Response {
        let status = match self.status() {
            BootStatus::Failed => "boot_failed",
            _ => "waiting_for_dependency",
        };
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(Unavailable {
                service: self.service,
                status,
            }),
        )
            .into_response()
    }

    /// A `Router` that delegates everything to the mounted routes, or answers
    /// 503 until there are any. Merge it *under* the health routes: those are
    /// matched first, and only what they do not match reaches this.
    pub fn fallback(self: &Arc<Self>) -> Router {
        let gate = Arc::clone(self);
        Router::new().fallback(move |req: Request| {
            let gate = Arc::clone(&gate);
            async move {
                match gate.mounted_router() {
                    Some(router) => router
                        .oneshot(req)
                        .await
                        .unwrap_or_else(|never: std::convert::Infallible| match never {}),
                    None => gate.unavailable(),
                }
            }
        })
    }
}

/// Repeat, forever, that this process booted degraded — and make it alertable.
///
/// Unlike a still-waiting service, this one does not repair itself: the reason
/// boot failed is not fixed by time. It needs a restart, and until then it must
/// not look like a healthy pod.
pub fn nag_boot_failed(service: &'static str, error: String) {
    metrics::gauge!("service_degraded", "service" => service).set(1.0);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(NAG_INTERVAL).await;
            tracing::error!(
                service,
                error = %error,
                "boot failed and will not retry; serving health only until restarted"
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use tower::ServiceExt;

    fn app_request(uri: &str) -> Request<Body> {
        Request::builder().uri(uri).body(Body::empty()).unwrap()
    }

    /// While booting, an app route must not 404 — a 404 is indistinguishable
    /// from "this route does not exist", which is exactly how O-3 disguised
    /// itself as "invalid username, password, or code" on the login screen.
    #[tokio::test]
    async fn booting_answers_503_not_404() {
        let gate = BootGate::booting("test-service");
        let resp = gate
            .fallback()
            .oneshot(app_request("/auth/login"))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(gate.status(), BootStatus::Waiting);
    }

    /// The whole point: a router handed over after the server is already
    /// serving takes effect without a restart.
    #[tokio::test]
    async fn mounting_after_the_fact_serves_the_real_router() {
        let gate = BootGate::booting("test-service");
        let app = gate.fallback();

        let before = app.clone().oneshot(app_request("/app")).await.unwrap();
        assert_eq!(before.status(), StatusCode::SERVICE_UNAVAILABLE);

        gate.mount(Router::new().route("/app", get(|| async { "mounted" })));

        let after = app.oneshot(app_request("/app")).await.unwrap();
        assert_eq!(after.status(), StatusCode::OK);
        let body = axum::body::to_bytes(after.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(&body[..], b"mounted");
        assert_eq!(gate.status(), BootStatus::Mounted);
    }

    /// Delegation must be transparent: once mounted, a genuinely absent route
    /// is the mounted router's 404, not the gate's 503. Otherwise every typo'd
    /// URL would look like a service that is still booting.
    #[tokio::test]
    async fn a_mounted_router_still_owns_its_own_404() {
        let gate = BootGate::booting("test-service");
        let app = gate.fallback();
        gate.mount(Router::new().route("/app", get(|| async { "mounted" })));

        let resp = app.oneshot(app_request("/nope")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    /// A boot that failed for a reason waiting cannot repair stays 503 and
    /// stays distinguishable from one that is still waiting.
    #[tokio::test]
    async fn a_failed_boot_stays_unavailable() {
        let gate = BootGate::booting("test-service");
        gate.fail();
        assert_eq!(gate.status(), BootStatus::Failed);
        let resp = gate.fallback().oneshot(app_request("/app")).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    /// The non-deferred callers (`run_service`, web-ui's direct
    /// `health_router`) must be ready from the first request.
    #[test]
    fn a_service_with_nothing_deferred_is_ready_immediately() {
        assert_eq!(
            BootGate::ready("test-service").status(),
            BootStatus::Mounted
        );
    }
}
