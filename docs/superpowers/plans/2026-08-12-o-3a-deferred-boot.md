# O-3a — Deferred Boot Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Bind the listener and serve `/healthz` *before* connecting to Postgres/Redis, retry the connect with no deadline, and mount the real router once the dependency arrives — so a slow dependency never again costs a manual restart.

**Architecture:** A new `common::deferred::BootGate` holds a `Router` behind an `RwLock` and is installed as the fallback under the health routes. `common::server::run_service_deferred(service, boot)` builds the health router, binds, spawns `boot`, and serves; when `boot` returns `Ok(router)` the gate mounts it, and every request that is not `/healthz`, `/readyz` or `/metrics` is delegated to it. Until then those requests get `503`, and `/readyz` reports `waiting_for_dependency`.

**Tech Stack:** Rust, tokio, axum 0.8.9, tower 0.5 (`util` feature, for `ServiceExt::oneshot`), metrics/metrics-exporter-prometheus, sqlx, redis.

**Spec:** `docs/superpowers/specs/2026-08-12-o-3a-serve-health-before-connecting-design.md`

## Global Constraints

- `just lint` must stay green: `cargo fmt --all --check` **and** `cargo clippy --workspace --all-targets -- -D warnings`. `-D warnings` is the CI gate.
- `just test` (= `cargo test --workspace`) must stay green after every task.
- Errors: `thiserror` in library crates, `anyhow` only at binary edges.
- Never log a credential. The redis URL may embed a password — `context()` on it must not include the URL, and `connect_until_ready` must not inspect error contents.
- Conventional commits, one commit per task.
- Work happens on branch `o-3a-deferred-boot` (created in Task 0). The spec commit `a9c0fde` is already on `main`.
- Live paper verification is mandatory before this is called done (Task 8). A green `cargo test`, clean clippy and a green WASM build are **not** evidence — all three passed while every authed route crashed on cold load.

## Deviation from the spec

The spec sketches `BootGate::is_mounted() -> bool`. The implementation uses
`BootGate::status() -> BootStatus` (a three-state enum) instead, because
`/readyz` has to distinguish `waiting_for_dependency` from `boot_failed` and a
bool cannot. Nothing else in the spec changes.

## File Structure

| File | Responsibility |
|---|---|
| `crates/common/src/deferred.rs` (create) | `BootGate`, `BootStatus`, the 503 fallback, the boot-failed nag, `NAG_INTERVAL`. No sockets, no metrics recorder — unit testable on its own. |
| `crates/common/src/server.rs` (modify) | `run_service_deferred`; `/readyz` consults the gate; `health_router` unchanged for existing callers. |
| `crates/common/src/startup.rs` (modify) | `connect_until_ready` replaces `connect_with_retry`; `BUDGET`, the probe-arithmetic test and `warn_degraded_forever` are deleted. |
| `crates/common/src/lib.rs` (modify) | `pub mod deferred;` |
| `crates/common/Cargo.toml` (modify) | `tower` moves dev-dep → dep; the `test-util` comment is rewritten. |
| `crates/common/tests/deferred_boot_it.rs` (create) | The socket-level ordering proof: health answers 200 while boot is pending. |
| `services/gateway/src/main.rs` (modify) | Redis work moves into `boot`; a bad URL exits non-zero. |
| `services/core-api/src/main.rs` (modify) | Registry/producer/client hoisted above the bind; DB work and router assembly move into `boot`; every `Option<PgPool>` match collapses. |
| `docs/verification/2026-08-12-o-3a-deferred-boot.md` (create) | The live k3d record. |
| `docs/BACKLOG.md` (modify) | Close `O-3a`. |

---

### Task 0: Branch

- [ ] **Step 1: Create the working branch**

```bash
git checkout -b o-3a-deferred-boot
git status --short   # expect only the pre-existing modified .gitignore
```

---

### Task 1: `BootGate`

**Files:**
- Create: `crates/common/src/deferred.rs`
- Modify: `crates/common/src/lib.rs:13` (add `pub mod deferred;` in alphabetical position, before `pub mod prom;`)
- Modify: `crates/common/Cargo.toml` (move `tower` into `[dependencies]`)
- Test: inline `#[cfg(test)] mod tests` in `crates/common/src/deferred.rs`

**Interfaces:**
- Consumes: nothing.
- Produces: `common::deferred::{BootGate, BootStatus, NAG_INTERVAL, nag_boot_failed}` with
  - `BootGate::booting(service: &'static str) -> Arc<BootGate>`
  - `BootGate::ready(service: &'static str) -> Arc<BootGate>`
  - `BootGate::fallback(self: &Arc<Self>) -> Router`
  - `BootGate::mount(&self, routes: Router)`
  - `BootGate::fail(&self)`
  - `BootGate::status(&self) -> BootStatus` where `BootStatus` is `{ Waiting, Mounted, Failed }`, deriving `Debug, Clone, Copy, PartialEq, Eq`
  - `nag_boot_failed(service: &'static str, error: String)` — spawns the 5-minute reminder task and sets the `service_degraded` gauge.

- [ ] **Step 1: Move `tower` from dev-dependencies to dependencies**

In `crates/common/Cargo.toml`, add to `[dependencies]` (and delete the now-redundant `tower` dev-dependency line, keeping the `tokio` dev-dependency):

```toml
# `util` gives `ServiceExt::oneshot`, which deferred::BootGate uses to hand a
# request to the router it mounted after boot. Production code, not just tests.
tower = { workspace = true, features = ["util"] }
```

- [ ] **Step 2: Write the failing tests**

Create `crates/common/src/deferred.rs` containing ONLY the test module for now (the file will not compile yet — that is the point):

```rust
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
        assert_eq!(BootGate::ready("test-service").status(), BootStatus::Mounted);
    }
}
```

- [ ] **Step 3: Run the tests to verify they fail**

Run: `cargo test -p common deferred`
Expected: FAIL — compilation errors, `cannot find type BootGate in this scope`.

- [ ] **Step 4: Write the implementation**

Prepend to `crates/common/src/deferred.rs` (above the test module):

```rust
//! Serving `/healthz` before the dependency connect, and mounting the real
//! router once the dependency arrives.
//!
//! **O-3a.** `O-3` taught core-api and the gateway to retry a failed dependency
//! connect instead of degrading for good, but the retry ran *before* the
//! listener existed — so nothing answered `/healthz` while it waited and the
//! kubelet killed the container about 33 seconds in. The budget had to be
//! smaller than a liveness probe (15s), which meant a dependency slower than
//! that still cost the process its routes for its whole life, and cost a human
//! a `kubectl rollout restart`.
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
/// Transitions are one-way out of `Booting`, and `run_service_deferred` makes
/// exactly one of them exactly once.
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
    /// request. `health_router` uses this so the six services that do not wait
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

    /// Boot failed for a reason waiting cannot repair (migrations, a bad
    /// schema). The process stays up and keeps answering `/healthz` — it is
    /// deliberately allowed to boot degraded rather than crash — but it never
    /// reports ready, so it is out of the Service and cannot be sent a request
    /// it has no route for.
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
    /// 503 until there are any. Merge it *under* the health routes: they are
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
/// boot failed (a migration, a bad schema) is not fixed by time. It needs a
/// restart, and until then it must not look like a healthy pod.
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
```

Add to `crates/common/src/lib.rs`, keeping the module list alphabetical:

```rust
pub mod deferred;
```

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p common deferred`
Expected: PASS, 5 tests.

- [ ] **Step 6: Lint**

Run: `cargo fmt --all && cargo clippy -p common --all-targets -- -D warnings`
Expected: no warnings. (Check the exit code directly — piping `cargo fmt --check` into anything masks its exit code, and a fmt-dirty commit has reached main that way before.)

- [ ] **Step 7: Commit**

```bash
git add crates/common/src/deferred.rs crates/common/src/lib.rs crates/common/Cargo.toml
git commit -m "feat(common): a boot gate that can mount a router after the server is serving (O-3a)"
```

---

### Task 2: `run_service_deferred` and a readiness gate

**Files:**
- Modify: `crates/common/src/server.rs` (`AppState`, `health_router`, `readyz`; add `run_service_deferred`)
- Test: the existing `#[cfg(test)] mod tests` in `crates/common/src/server.rs`

**Interfaces:**
- Consumes: `common::deferred::{BootGate, BootStatus, nag_boot_failed}` from Task 1.
- Produces: `common::server::run_service_deferred<F, Fut>(service: &'static str, boot: F) -> anyhow::Result<()>` where `F: FnOnce() -> Fut + Send + 'static` and `Fut: Future<Output = anyhow::Result<Router>> + Send + 'static`. Also the private `health_router_gated(service: &'static str, gate: Arc<BootGate>) -> anyhow::Result<Router>`.

> `health_router` installs the process-global Prometheus recorder, so this
> crate's `server.rs` can only exercise it **once per test binary**. That is why
> there is one big test here rather than four small ones, and why Task 1's tests
> deliberately avoid the recorder entirely.

- [ ] **Step 1: Write the failing test**

Replace the body of the existing test in `crates/common/src/server.rs` with this (keep and extend the module-level comment explaining the single-test constraint):

```rust
    // A single test: `health_router` installs the process-global Prometheus
    // recorder (called at most once per process), so exercising it more than
    // once in this test binary would fail on an already-installed recorder.
    // Everything about the gate that does NOT need the recorder is tested in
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
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p common --lib server`
Expected: FAIL — `cannot find function health_router_gated in this scope`.

- [ ] **Step 3: Implement the gate in `server.rs`**

Add `use std::sync::Arc;` if absent, plus `use crate::deferred::{BootGate, BootStatus};`.

Add the gate to the state:

```rust
#[derive(Clone)]
struct AppState {
    service: &'static str,
    version: &'static str,
    prom: PrometheusHandle,
    clock: Arc<ClockMonitor>,
    gate: Arc<BootGate>,
}
```

Split `health_router` in two, keeping the public signature and behaviour identical (retain the existing doc comment on `health_router`):

```rust
pub fn health_router(service: &'static str) -> anyhow::Result<Router> {
    // Nothing deferred: ready from the first request, exactly as before.
    health_router_gated(service, BootGate::ready(service))
}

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
```

Replace `readyz`:

```rust
/// Readiness: 503 until the deferred routes are mounted, and on clock skew, so
/// k8s stops routing to a pod that would answer 404 for routes it has not built
/// yet — the symptom that made O-3 read as "invalid username, password, or
/// code" on the login screen.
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
```

`Health.status` is already `&'static str`, so the struct does not change.

- [ ] **Step 4: Implement `run_service_deferred`**

Add below `run_service`:

```rust
/// Boot the standard runtime **before** the service's dependencies, and mount
/// the service's routes whenever `boot` finishes.
///
/// The order is the entire point of O-3a: `health_router` is built, the
/// listener is bound, and only then is `boot` spawned. `/healthz` therefore
/// answers 200 for the whole of a retry that may last minutes, so the retry can
/// last minutes — under `run_service` the same wait was killed by the liveness
/// probe at ~33 seconds and had to be capped at 15.
///
/// `boot` returning `Err` is for failures waiting cannot repair (a failed
/// migration). The process stays up and health-only, never reports ready, and
/// nags every five minutes; that is the one case still needing a restart.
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
```

- [ ] **Step 5: Run the test to verify it passes**

Run: `cargo test -p common --lib`
Expected: PASS.

- [ ] **Step 6: Confirm nothing else broke**

Run: `cargo test --workspace`
Expected: PASS (no caller has changed yet; `run_service`, `run` and `health_router` kept their signatures).

- [ ] **Step 7: Lint and commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add crates/common/src/server.rs
git commit -m "feat(common): run_service_deferred serves health before boot, readiness waits for the mount (O-3a)"
```

---

### Task 3: The ordering proof

**Files:**
- Create: `crates/common/tests/deferred_boot_it.rs`

**Interfaces:**
- Consumes: `common::server::run_service_deferred` from Task 2, `BIND_ADDR` from `common::config::bind_addr`.
- Produces: nothing consumed by later tasks.

> This is the most valuable test in the plan. Every router-level test from Tasks
> 1–2 still passes if someone writes `let routes = boot().await?;` *before* the
> bind — which is precisely the defect. Only a real socket catches it. Steps 4–5
> are a deliberate mutation to prove the test can fail.

- [ ] **Step 1: Check the crate edition**

Run: `grep -n 'edition' Cargo.toml`
If the workspace is edition 2024, `std::env::set_var` is `unsafe` and the call below must be wrapped in `unsafe { }`. Adjust the test accordingly.

- [ ] **Step 2: Write the test**

Create `crates/common/tests/deferred_boot_it.rs`:

```rust
//! O-3a's load-bearing property, at the socket: `/healthz` answers 200 while
//! boot is still pending.
//!
//! Its own binary, because `health_router` installs the process-global
//! Prometheus recorder and there can only be one per process.
//!
//! Written against a real TcpStream rather than a router, deliberately. The bug
//! this guards against is an ordering bug — `boot().await` before `bind()` —
//! and every in-process router test passes just as happily with the order
//! wrong. Raw HTTP/1.1 keeps it dependency-free.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

/// Ask for `path` and return the whole response, status line first.
async fn get(addr: &str, path: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let req = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.expect("write");
    let mut buf = String::new();
    stream.read_to_string(&mut buf).await.expect("read");
    buf
}

/// Poll `path` until its response contains `want`, or give up after ~5s.
async fn wait_for(addr: &str, path: &str, want: &str) -> bool {
    for _ in 0..100 {
        if let Ok(mut stream) = TcpStream::connect(addr).await {
            let req = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
            if stream.write_all(req.as_bytes()).await.is_ok() {
                let mut buf = String::new();
                if stream.read_to_string(&mut buf).await.is_ok() && buf.contains(want) {
                    return true;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn health_answers_while_boot_is_pending_then_routes_mount() {
    // Take a port, learn its number, give it back.
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = probe.local_addr().unwrap().to_string();
    drop(probe);
    std::env::set_var("BIND_ADDR", &addr);

    // `boot` cannot finish until this channel is released, standing in for a
    // Postgres that is not answering yet.
    let (release, held) = oneshot::channel::<()>();
    tokio::spawn(common::server::run_service_deferred(
        "test-service",
        move || async move {
            held.await.ok();
            Ok(axum::Router::new().route("/app", axum::routing::get(|| async { "mounted" })))
        },
    ));

    assert!(
        wait_for(&addr, "/healthz", "200 OK").await,
        "liveness must be served while boot is still pending — this is the \
         whole of O-3a; without it the kubelet kills the container at ~33s"
    );

    let booting = get(&addr, "/app").await;
    assert!(
        booting.starts_with("HTTP/1.1 503"),
        "an unmounted route must be 503, not 404; got: {booting}"
    );

    release.send(()).unwrap();

    assert!(
        wait_for(&addr, "/app", "200 OK").await,
        "routes must mount in the same process once boot finishes"
    );
    let ready = get(&addr, "/readyz").await;
    assert!(
        ready.starts_with("HTTP/1.1 200"),
        "readiness must follow the mount; got: {ready}"
    );
}
```

- [ ] **Step 3: Run it**

Run: `cargo test -p common --test deferred_boot_it`
Expected: PASS.

- [ ] **Step 4: Mutate the implementation to prove the test bites**

Temporarily edit `crates/common/src/server.rs::run_service_deferred` to await boot before binding:

```rust
    // TEMPORARY — mutation check, revert immediately after.
    let routes = boot().await?;
    gate.mount(routes);
    let listener = tokio::net::TcpListener::bind(addr).await?;
```

Run: `cargo test -p common --test deferred_boot_it`
Expected: **FAIL** on the "liveness must be served while boot is still pending" assertion.

- [ ] **Step 5: Revert the mutation and re-run**

Run: `git checkout crates/common/src/server.rs && cargo test -p common --test deferred_boot_it`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add crates/common/tests/deferred_boot_it.rs
git commit -m "test(common): prove health is served while boot is pending (O-3a)"
```

---

### Task 4: `connect_until_ready`

**Files:**
- Modify: `crates/common/src/startup.rs` (add the new function and its tests; leave `connect_with_retry` in place for now so the callers keep compiling)

**Interfaces:**
- Consumes: `common::deferred::NAG_INTERVAL` from Task 1.
- Produces: `common::startup::connect_until_ready<T, E, F, Fut>(dependency: &'static str, connect: F) -> T` where `F: FnMut() -> Fut`, `Fut: Future<Output = Result<T, E>>`, `E: Display`. Note it returns `T`, not `Option<T>`: there is no give-up path.

- [ ] **Step 1: Write the failing tests**

Add to the `tests` module in `crates/common/src/startup.rs`:

```rust
    /// The O-3a case that `connect_with_retry` could not serve: a dependency
    /// that takes minutes. With health served throughout, minutes are fine.
    #[tokio::test(start_paused = true)]
    async fn a_dependency_five_minutes_late_is_still_picked_up() {
        let started = tokio::time::Instant::now();
        let got = connect_until_ready("postgres", move || async move {
            if started.elapsed() < Duration::from_secs(300) {
                Err("Temporary failure in name resolution".to_string())
            } else {
                Ok(7u8)
            }
        })
        .await;
        assert_eq!(got, 7);
        assert!(started.elapsed() >= Duration::from_secs(300));
    }

    /// And there is no deadline it can quit at. The old budget existed only
    /// because nothing served `/healthz` during the wait; something does now.
    #[tokio::test(start_paused = true)]
    async fn there_is_no_budget_to_give_up_at() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let never = connect_until_ready("redis", move || {
            let c = c.clone();
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Err::<(), _>("connection refused".to_string())
            }
        });
        // Ten virtual minutes in, it is still trying rather than having
        // returned some "gave up" value — the loop has no such value to return.
        assert!(
            tokio::time::timeout(Duration::from_secs(600), never)
                .await
                .is_err(),
            "connect_until_ready must never return without a connection"
        );
        assert!(
            calls.load(Ordering::SeqCst) > 20,
            "expected repeated attempts across ten minutes, got {}",
            calls.load(Ordering::SeqCst)
        );
    }

    #[tokio::test]
    async fn a_healthy_dependency_costs_no_delay_until_ready() {
        let started = tokio::time::Instant::now();
        let got: u8 = connect_until_ready("postgres", || async { Ok::<u8, String>(7) }).await;
        assert_eq!(got, 7);
        assert!(started.elapsed() < Duration::from_millis(100));
    }
```

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p common startup`
Expected: FAIL — `cannot find function connect_until_ready`.

- [ ] **Step 3: Implement**

Add to `crates/common/src/startup.rs`:

```rust
/// Run `connect` until it succeeds, backing off between attempts. There is no
/// budget: the caller runs inside [`crate::server::run_service_deferred`], so
/// `/healthz` is being served throughout and waiting costs nothing but
/// readiness.
///
/// `dependency` names the thing being connected to (`"postgres"`, `"redis"`)
/// and appears in every log line and on the gauge. Errors are logged with the
/// attempt number and nothing else about them is inspected, so a caller must
/// not bake a credential into the error it returns — the two current callers
/// pass through sqlx/redis errors, which carry the host but not the password.
///
/// The first attempt runs immediately, so a healthy dependency costs nothing.
pub async fn connect_until_ready<T, E, F, Fut>(dependency: &'static str, mut connect: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    let started = tokio::time::Instant::now();
    let mut attempt: u32 = 0;
    let mut next_nag = crate::deferred::NAG_INTERVAL;
    loop {
        match connect().await {
            Ok(value) => {
                metrics::gauge!("service_waiting_for_dependency", "dependency" => dependency)
                    .set(0.0);
                if attempt > 0 {
                    tracing::info!(
                        dependency,
                        attempt,
                        elapsed_secs = started.elapsed().as_secs(),
                        "dependency reachable after retrying"
                    );
                }
                return value;
            }
            Err(e) => {
                metrics::gauge!("service_waiting_for_dependency", "dependency" => dependency)
                    .set(1.0);
                let elapsed = started.elapsed();
                let delay = delay_for(attempt);
                tracing::warn!(
                    dependency,
                    error = %e,
                    attempt,
                    retry_in_secs = delay.as_secs(),
                    "dependency unreachable; retrying"
                );
                // A wait long enough to matter says so on its own schedule; a
                // line logged once at boot is a line nobody reads.
                if elapsed >= next_nag {
                    tracing::error!(
                        dependency,
                        waiting_secs = elapsed.as_secs(),
                        "still waiting for dependency; routes are not mounted and \
                         this service is not ready"
                    );
                    next_nag += crate::deferred::NAG_INTERVAL;
                }
                tokio::time::sleep(delay).await;
                attempt = attempt.saturating_add(1);
            }
        }
    }
}
```

- [ ] **Step 4: Run to verify they pass**

Run: `cargo test -p common startup`
Expected: PASS (the old `connect_with_retry` tests are still present and still pass).

- [ ] **Step 5: Lint and commit**

```bash
cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings
git add crates/common/src/startup.rs
git commit -m "feat(common): connect_until_ready retries a dependency with no deadline (O-3a)"
```

---

### Task 5: Gateway boots deferred

**Files:**
- Modify: `services/gateway/src/main.rs` (whole `main`)

**Interfaces:**
- Consumes: `run_service_deferred` (Task 2), `connect_until_ready` (Task 4).
- Produces: nothing.

- [ ] **Step 1: Rewrite `main`**

Replace `services/gateway/src/main.rs::main` (keep the file's module docs and imports, adding `use anyhow::Context;`):

```rust
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    let cfg = GatewayConfig::from_env();

    // A malformed connection string is a configuration error, and waiting does
    // not repair one — so this exits non-zero rather than serving health-only
    // forever. Note the URL itself is NOT in the context: it can carry a
    // password.
    let client = redis::Client::open(cfg.redis_url.clone()).context("redis url invalid")?;

    // Everything below runs *after* the listener is bound and `/healthz` is
    // answering (O-3a). Redis arriving late — a node reboot where CoreDNS is
    // not serving yet — costs readiness for as long as it takes and nothing
    // else. Before this, the same wait was capped at 15s by the liveness probe,
    // and a slower Redis meant no `/ws` for the life of the process while the
    // pod reported 1/1 Running.
    common::server::run_service_deferred("gateway", move || async move {
        let conn = common::startup::connect_until_ready("redis", || {
            client.get_multiplexed_async_connection()
        })
        .await;

        let (tx, _rx): (Broadcast, broadcast::Receiver<_>) = broadcast::channel(BROADCAST_CAP);

        // Ingest loops (quotes / cryptomid / orders).
        {
            let (b, c, t) = (cfg.brokers.clone(), conn.clone(), tx.clone());
            tokio::spawn(async move {
                if let Err(e) = ingest::run_quotes(b, c, t).await {
                    tracing::error!(error = %e, "gateway quotes loop exited");
                }
            });
        }
        {
            let (b, c, t) = (cfg.brokers.clone(), conn.clone(), tx.clone());
            tokio::spawn(async move {
                if let Err(e) = ingest::run_cryptomid(b, c, t).await {
                    tracing::error!(error = %e, "gateway cryptomid loop exited");
                }
            });
        }
        {
            let (b, c, t) = (cfg.brokers.clone(), conn.clone(), tx.clone());
            tokio::spawn(async move {
                if let Err(e) = ingest::run_orders(b, c, t).await {
                    tracing::error!(error = %e, "gateway orders loop exited");
                }
            });
        }

        let state = WsState {
            conn,
            tx,
            http: reqwest::Client::new(),
            core_api_url: cfg.core_api_url.clone(),
            conflate: cfg.conflate,
            max_instruments: cfg.max_instruments,
        };
        tracing::info!("gateway ws ENABLED");
        Ok(ws_route(state))
    })
    .await
}
```

- [ ] **Step 2: Build, test, lint**

Run: `cargo test -p gateway && cargo clippy -p gateway --all-targets -- -D warnings`
Expected: PASS, no warnings.

- [ ] **Step 3: Commit**

```bash
cargo fmt --all
git add services/gateway/src/main.rs
git commit -m "fix(gateway): serve health before connecting redis, mount /ws whenever it arrives (O-3a)"
```

---

### Task 6: core-api boots deferred

**Files:**
- Modify: `services/core-api/src/main.rs` (`main`, plus new `BrokerDeps`, `BuildRoutes`, `SubmitArm`, `submit_arm`, `build_routes`)

**Interfaces:**
- Consumes: `run_service_deferred` (Task 2), `connect_until_ready` (Task 4).
- Produces: nothing.

> The router assembly moves verbatim apart from losing its `Option<PgPool>`
> matches — inside `boot` the pool always exists. This is the order path; do not
> take the opportunity to improve anything else in it.

- [ ] **Step 1: Rewrite `main` and add the boot plumbing**

Replace everything from `#[tokio::main]` down to (but not including) `fn build_client` in `services/core-api/src/main.rs`. Add `use anyhow::Context;` to the imports.

```rust
/// Broker-side dependencies built **before** the listener binds, so a broken
/// `instruments.yaml` or Kafka client config still exits non-zero instead of
/// becoming a permanently-unready pod. Neither touches the network here, and
/// neither is repaired by waiting.
struct BrokerDeps {
    registry: Arc<contracts::registry::Registry>,
    producer: Arc<bus::Producer>,
    client: Arc<TradingClient>,
}

/// Everything `build_routes` needs that was parsed before the bind.
struct BuildRoutes {
    pool: sqlx::PgPool,
    brokers: String,
    submit_cfg: Option<SubmitConfig>,
    reconcile_cfg: Option<ReconcileConfig>,
    auth_cfg: AuthConfig,
    broker_deps: Option<BrokerDeps>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let brokers = common::config::env_or("KAFKA_BROKERS", "localhost:9092");
    let pg = oms::db::PgConfig::from_env();

    // Pure env parsing: no I/O, and a bad value is a configuration error that
    // must keep exiting non-zero rather than becoming a degraded pod.
    let submit_cfg = SubmitConfig::from_env()?;
    let reconcile_cfg = ReconcileConfig::from_env()?;
    let auth_cfg = AuthConfig::from_env();

    let broker_deps = if submit_cfg.is_some() || reconcile_cfg.is_some() {
        Some(BrokerDeps {
            registry: Arc::new(contracts::registry::Registry::load_default()?),
            producer: Arc::new(bus::Producer::connect(&brokers)?),
            client: build_client(&submit_cfg),
        })
    } else {
        None
    };

    // O-3a: the listener binds and `/healthz` answers before any of the below
    // runs. Postgres arriving late used to cost core-api its whole surface for
    // the life of the process — login answered "Invalid username, password, or
    // code" because `/auth/*` did not exist, and a 404 is indistinguishable
    // from a rejection. Now it costs readiness until it arrives, and the routes
    // mount whenever that is.
    common::server::run_service_deferred("core-api", move || async move {
        let pool = common::startup::connect_until_ready("postgres", || oms::db::connect(&pg)).await;

        // Only the CONNECT is retried. A migration failure means Postgres
        // answered and the schema is wrong; waiting does not repair that, so it
        // fails boot and the pod stays unready until someone fixes it.
        oms::db::run_migrations(&pool)
            .await
            .context("migrations failed; the schema is wrong and waiting will not repair it")?;

        Ok(build_routes(BuildRoutes {
            pool,
            brokers,
            submit_cfg,
            reconcile_cfg,
            auth_cfg,
            broker_deps,
        })
        .await)
    })
    .await
}

/// The submission arm (D) plus the admin panic surface, and the two things the
/// rest of the assembly needs to know about them.
struct SubmitArm {
    router: Router,
    protect_deps: Option<core_api::submit::protect::ProtectDeps>,
    enabled: bool,
}

/// Build the D router, and start reconciliation if it is configured.
async fn submit_arm(
    pool: &sqlx::PgPool,
    deps: BrokerDeps,
    submit_cfg: Option<SubmitConfig>,
    reconcile_cfg: Option<ReconcileConfig>,
) -> SubmitArm {
    let BrokerDeps {
        registry,
        producer,
        client,
    } = deps;

    // The R-BL9 fill trigger, handed to the OMS loop by the caller: that loop
    // is where a fill first becomes known, and a filled bot entry needs its
    // broker-held stop placed then — not one reconcile interval later.
    let protect_deps = Some(core_api::submit::protect::ProtectDeps {
        pool: pool.clone(),
        client: client.clone(),
        registry: registry.clone(),
    });

    if let Some(rc) = reconcile_cfg {
        let deps = ReconcileDeps {
            pool: pool.clone(),
            client: client.clone(),
            producer: producer.clone(),
            registry: registry.clone(),
            lookback: rc.lookback,
            pending_grace_ns: rc.pending_grace_ns,
        };
        let interval = rc.interval;
        tracing::info!("reconciliation ENABLED");
        tokio::spawn(async move { sweep::run(deps, interval).await });
    } else {
        tracing::info!("reconciliation disabled");
    }

    match submit_cfg {
        Some(cfg) => {
            let state = SubmitState {
                pool: pool.clone(),
                client,
                producer,
                registry,
                limits: RiskLimits {
                    max_notional: cfg.max_notional,
                    max_qty: cfg.max_qty,
                },
                max_quote_age_ns: cfg.max_quote_age_ns,
                shortability: Arc::new(core_api::risk::shortability::ShortabilityCache::new(
                    cfg.shortability_ttl,
                )),
                quote_cache: connect_quote_cache().await,
            };
            tracing::info!("submission arm ENABLED");
            tracing::info!("emergency admin controls ENABLED");
            let admin_state = admin::AdminState {
                submit: state.clone(),
                // One guard for the whole process: axum clones AdminState per
                // request, and every clone must share the same in-flight state
                // or the guard against a concurrent second sweep guards nothing.
                panic_guard: Arc::new(admin::panic_guard::PanicGuard::new(
                    admin::panic_guard::PANIC_GUARD_TTL_NS,
                )),
            };
            SubmitArm {
                router: submit::router(state).merge(admin::router(admin_state)),
                protect_deps,
                enabled: true,
            }
        }
        None => {
            tracing::info!("submission arm disabled");
            SubmitArm {
                router: Router::new(),
                protect_deps,
                enabled: false,
            }
        }
    }
}

/// Assemble every route this process serves. Called from `boot`, so the pool is
/// present by construction — there is no "no DB" arm any more.
async fn build_routes(d: BuildRoutes) -> Router {
    let BuildRoutes {
        pool,
        brokers,
        submit_cfg,
        reconcile_cfg,
        auth_cfg,
        broker_deps,
    } = d;

    let arm = match broker_deps {
        Some(deps) => submit_arm(&pool, deps, submit_cfg, reconcile_cfg).await,
        None => {
            tracing::info!("submission arm + reconciliation disabled");
            SubmitArm {
                router: Router::new(),
                protect_deps: None,
                enabled: false,
            }
        }
    };

    // OMS consume loop (B), carrying the R-BL9 fill trigger.
    {
        let pool = pool.clone();
        let protect_deps = arm.protect_deps;
        tokio::spawn(async move {
            if let Err(err) = oms::consume::run(brokers, pool, protect_deps).await {
                tracing::error!(error = %err, "OMS consume loop exited");
            }
        });
    }

    // Strategy registry (M): independent of the D submission arm.
    tracing::info!("strategy registry ENABLED");
    let strategy_registry_router = core_api::strategy_registry::router(
        core_api::strategy_registry::StrategyRegistryState { pool: pool.clone() },
    );

    // Leaderboard (composite ranking, Slice N).
    tracing::info!("leaderboard ENABLED");
    let leaderboard_router = Router::new()
        .route(
            "/leaderboard",
            axum::routing::get(core_api::leaderboard::leaderboard),
        )
        .with_state(pool.clone());

    // Capabilities: mounted independently of the submission arm, unlike
    // everything else that arm gates. A client has to be able to ask "is
    // trading disarmed on purpose?" precisely when the submission arm is
    // absent, and to see paper-vs-live regardless.
    let capabilities_router =
        core_api::capabilities::router(core_api::capabilities::CapabilitiesState {
            submit_enabled: arm.enabled,
            mode: core_api::capabilities::mode_for(&common::config::env_or(
                "ALPACA_TRADING_REST_URL",
                "https://paper-api.alpaca.markets",
            )),
        });

    let protected_extra = arm
        .router
        .merge(strategy_registry_router)
        .merge(leaderboard_router)
        .merge(capabilities_router);

    // Auth (F): wrap the protected surface when enabled.
    if auth_cfg.enabled {
        let limiter = Arc::new(Mutex::new(RateLimiter::new(
            auth_cfg.rate_max,
            auth_cfg.rate_window_ns,
        )));
        let auth_state = AuthState {
            pool: pool.clone(),
            limiter,
            cookie_secure: auth_cfg.cookie_secure,
            session_ttl_ns: auth_cfg.session_ttl_ns,
        };
        let mw_state = AuthMwState {
            pool,
            csrf_exempt_prefixes: Arc::new(auth_cfg.csrf_exempt_prefixes),
            bot_service_token: Arc::new(auth_cfg.bot_service_token.clone()),
        };
        tracing::info!("auth ENABLED");
        auth_http::build_router(auth_state, mw_state, protected_extra)
    } else {
        tracing::warn!("auth DISABLED; order routes are unauthenticated");
        protected_extra
    }
}
```

- [ ] **Step 2: Build**

Run: `cargo check -p core-api`
Expected: compiles. Fix import fallout (`sqlx::PgPool` may need adding; `Duration` and `Mutex` are already imported and still used by `build_client`).

- [ ] **Step 3: Test and lint**

Run: `cargo test -p core-api && cargo clippy -p core-api --all-targets -- -D warnings`
Expected: PASS, no warnings.

- [ ] **Step 4: Commit**

```bash
cargo fmt --all
git add services/core-api/src/main.rs
git commit -m "fix(core-api): serve health before connecting postgres, mount the order path whenever it arrives (O-3a)"
```

---

### Task 7: Delete the path that had to lose

**Files:**
- Modify: `crates/common/src/startup.rs` (delete `connect_with_retry`, `BUDGET`, `NAG_INTERVAL`, `warn_degraded_forever` and the obsolete tests; rewrite the module docs)
- Modify: `crates/common/Cargo.toml` (rewrite the `test-util` dev-dependency comment)

**Interfaces:**
- Consumes: nothing.
- Produces: nothing. This task only removes.

> Deleting `budget_fits_inside_the_liveness_probe_window` is deliberate and is
> the reason Task 3 exists: that test pinned probe arithmetic which no longer
> constrains anything, and its replacement is the socket test proving the
> constraint is gone.

- [ ] **Step 1: Delete**

From `crates/common/src/startup.rs` remove: `BUDGET`, `NAG_INTERVAL`, `connect_with_retry`, `warn_degraded_forever`, and the tests `budget_fits_inside_the_liveness_probe_window`, `a_healthy_dependency_costs_no_delay`, `a_dependency_that_arrives_late_is_picked_up`, `a_dependency_that_never_arrives_gives_up_and_degrades`, `a_dependency_arriving_late_in_the_budget_is_still_caught`.

Keep: `BACKOFF_BASE`, `BACKOFF_MAX`, `delay_for`, `delay_grows_then_caps`, `a_large_attempt_does_not_overflow`, and Task 4's three tests.

- [ ] **Step 2: Rewrite the module docs**

Replace the `//!` header of `crates/common/src/startup.rs`:

```rust
//! Waiting for a startup dependency that may arrive late.
//!
//! **O-3.** On 2026-08-12 a docker restart brought core-api and the gateway up
//! before CoreDNS was serving, both got `failed to lookup address information:
//! Temporary failure in name resolution`, and both fell back to health-only
//! permanently — while reporting `1/1 Running`, because health-only is exactly
//! what a health probe measures. Login answered "Invalid username, password, or
//! code" (there was no `/auth/*` at all, and a 404 is indistinguishable from a
//! rejection) and the Dashboard sat on "reconnecting…". The race it lost was
//! measured in seconds; the outage it was treated as was unbounded.
//!
//! **O-3a.** The first fix retried, but the retry ran before anything served
//! `/healthz`, so it had to fit inside a liveness probe — 15 seconds — and a
//! slower dependency still cost the process its routes for good. The budget is
//! gone: callers now run inside [`crate::server::run_service_deferred`], which
//! binds the listener and answers `/healthz` *before* calling any of this, and
//! mounts the real router whenever [`connect_until_ready`] returns. Waiting
//! costs readiness and nothing else.
//!
//! **This is for dependencies that may arrive late, not for absent config.**
//! feed-handlers without Alpaca credentials, mcp-server without its tokens and
//! bot-runtime without a spec path boot health-only, and those must NOT use
//! this: a credential that was never supplied does not become supplied by
//! waiting. Neither does a malformed URL or a failed migration — those fail
//! boot, so the pod stays unready and says why.
```

- [ ] **Step 3: Rewrite the dev-dependency comment**

In `crates/common/Cargo.toml`, replace the `tokio` dev-dependency comment:

```toml
# `test-util` gives `#[tokio::test(start_paused = true)]`, which auto-advances
# the clock over `tokio::time::sleep`. startup::connect_until_ready has no
# deadline, so its tests cover a dependency arriving five minutes late and a
# loop still trying ten minutes in — real time would make both untenable and
# someone would delete the tests rather than the wait. Test-only: it is NOT in
# [dependencies], so no service binary links tokio's test clock.
tokio = { workspace = true, features = ["test-util"] }
```

- [ ] **Step 4: Verify the whole workspace**

Run: `cargo test --workspace`
Expected: PASS.

Run: `cargo clippy --workspace --all-targets -- -D warnings`
Expected: no warnings.

Run: `cargo fmt --all --check ; echo "fmt exit=$?"`
Expected: `fmt exit=0`. Check the exit code directly — do not pipe `--check` into anything.

- [ ] **Step 5: Confirm nothing references the removed API**

Run: `grep -rn "connect_with_retry\|warn_degraded_forever" --include="*.rs" services crates`
Expected: no matches.

- [ ] **Step 6: Commit**

```bash
git add crates/common/src/startup.rs crates/common/Cargo.toml
git commit -m "refactor(common): drop the probe-bounded retry budget, superseded by deferred boot (O-3a)"
```

---

### Task 8: Live verification on k3d

**Files:**
- Create: `docs/verification/2026-08-12-o-3a-deferred-boot.md`

> Standing authorization covers the paper account: run it, do not ask. Leave the
> account flat (0 positions, 0 open orders) and say so. k3d **is armed** — it can
> place real paper orders. Browser at `http://localhost:8080` (the ingress),
> never a web-ui port-forward.

- [ ] **Step 1: Build the branch into the cluster**

Run `tilt up` (or `tilt ci`) and wait for core-api and gateway to rebuild from this branch. `strategy-controller` is not in the Tiltfile and will not rebuild; it is not touched by this change.

- [ ] **Step 2: Identify the dependency workloads**

Run: `kubectl get deploy,sts -A | grep -i "postgres\|redis\|core-api\|gateway"`
Record the exact names and namespace for the commands below.

- [ ] **Step 3: Take Postgres away and restart core-api**

```bash
kubectl scale deploy/<postgres> --replicas=0
kubectl rollout restart deploy/core-api
```

- [ ] **Step 4: Watch the window that used to kill it**

```bash
kubectl get pod -l app=core-api -w   # leave running ~90s
```

Expected, and all four must hold: `Running`, `0/1` ready, `restarts=0`, and still alive well past 33 seconds — the point at which the 120s budget produced exit 137.

```bash
kubectl logs -l app=core-api --tail=50
```
Expected: repeated `dependency unreachable; retrying` with `retry_in_secs` growing to 30.

- [ ] **Step 5: Confirm the gauge is real**

```bash
kubectl exec deploy/core-api -- wget -qO- localhost:8080/metrics | grep service_waiting_for_dependency
```
Expected: `service_waiting_for_dependency{dependency="postgres"} 1`.

This settles the spec's open hypothesis — that `service_degraded` was previously
set before the Prometheus recorder existed and so never appeared at all. Record
what is actually observed, either way.

- [ ] **Step 6: Give Postgres back**

```bash
kubectl scale deploy/<postgres> --replicas=1
kubectl logs -l app=core-api --tail=20 -f
```
Expected, in the **same** container: `dependency reachable after retrying` with `elapsed_secs` well past 15, then `auth ENABLED`, then `routes mounted; service is ready`. Then `kubectl get pod -l app=core-api` shows `1/1` with `restarts=0`.

- [ ] **Step 7: Prove the late-mounted order path actually trades**

Log in at `http://localhost:8080`, then place and close a small crypto position (crypto fills same-session; equities can sit unfilled outside RTH). If the browser is unavailable — MCP Chrome often has no `DISPLAY` — drive the web-ui's own server functions instead (`/api/place_order`, `/api/close_position`), remembering `require_same_origin` needs a `Sec-Fetch-Site: same-origin` header.

Expected: the order reaches Alpaca paper and fills, the position closes, and the account ends flat.

- [ ] **Step 8: Repeat for the gateway**

```bash
kubectl scale deploy/<redis> --replicas=0
kubectl rollout restart deploy/gateway
# watch past 60s: Running, 0/1, restarts=0
kubectl scale deploy/<redis> --replicas=1
```
Expected: `gateway ws ENABLED` in the same container, `1/1`, and live quotes on the Dashboard — not "reconnecting…", not em-dash prices.

- [ ] **Step 9: Write the verification record**

Create `docs/verification/2026-08-12-o-3a-deferred-boot.md` with the exact commands run, observed pod states and timings, log lines quoted verbatim, the `/metrics` output, order ids and fill prices, the final flat account state, and anything that did **not** behave as the spec predicted.

- [ ] **Step 10: Commit**

```bash
git add docs/verification/2026-08-12-o-3a-deferred-boot.md
git commit -m "docs: live verification of deferred boot (O-3a)"
```

---

### Task 9: Close the item

**Files:**
- Modify: `docs/BACKLOG.md:23` (the `O-3a` row) and the surrounding prose
- Modify: `~/.claude/projects/-home-johnathon-src-capybara-platform/memory/startup-retry-is-bounded-by-the-liveness-probe.md` and its `MEMORY.md` index line

- [ ] **Step 1: Close `O-3a` in the backlog**

Remove the `O-3a` row from the open table and replace the "`O-3a` is the leftover of `O-3`" paragraph with a closing note stating what changed, what was proven live (quoting the timings and the same-container evidence from Task 8), and the behaviour changes an operator will notice: an unready pod leaves the Service, a rollout blocks while a dependency is down, and a malformed redis URL now exits non-zero.

- [ ] **Step 2: Correct the superseded memory, body and index line together**

The memory `startup-retry-is-bounded-by-the-liveness-probe` is now false: the budget is gone and the probe no longer bounds anything. Rewrite the body to say what is true (health is served before the connect; the retry has no deadline; routes mount late; `boot` returning `Err` is the one case still needing a restart) and update its one-line entry in `MEMORY.md` in the same edit — the index line is what loads into context, and a corrected body under a stale pointer reads as confirmation of the stale claim.

- [ ] **Step 3: Commit**

```bash
git add docs/BACKLOG.md
git commit -m "docs: close O-3a — a late dependency no longer costs a restart"
```

- [ ] **Step 4: Final gate**

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check ; echo "fmt exit=$?"
```
Expected: all green, `fmt exit=0`.

---

## Self-Review

**Spec coverage.** `BootGate` → Task 1. `run_service_deferred` + readiness → Task 2. The ordering property → Task 3. `connect_until_ready`, no budget, the waiting nag and gauge → Task 4. Gateway (bad URL crashes, redis work deferred) → Task 5. core-api (hoisted registry/producer/client, migrations fail boot, `Option<PgPool>` collapse) → Task 6. Deleting `BUDGET`, the probe test and `warn_degraded_forever`, rewriting both the module docs and the dev-dep comment → Task 7. Live verification including the gauge hypothesis and the paper order → Task 8. Backlog and memory → Task 9.

**Type consistency.** `BootGate::{booting, ready, mount, fail, status, fallback}` and `BootStatus::{Waiting, Mounted, Failed}` are defined in Task 1 and used with those exact names in Tasks 2 and 3. `connect_until_ready(dependency: &'static str, connect)` returns `T` in Task 4 and is called that way in Tasks 5 and 6 (both pass string literals, which the metrics label requires). `nag_boot_failed(service, String)` is defined in Task 1 and called in Task 2. `BrokerDeps`, `BuildRoutes`, `SubmitArm` and `submit_arm` are defined and used only in Task 6.
