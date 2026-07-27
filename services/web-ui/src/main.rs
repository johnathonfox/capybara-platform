mod api;
mod app;
mod auth;
mod components;
mod screens;
#[cfg(feature = "server")]
mod server;

use app::App;

/// The server build owns the platform health routes (`/healthz`, `/readyz`,
/// `/metrics`) directly rather than delegating to `common::run_service`:
/// `dioxus_server::serve` binds its own listener (`IP`/`PORT` env, set by dx
/// at build/run time — see `services/web-ui/Dockerfile`), so merging
/// `common::health_router` into the same `axum::Router` puts the Dioxus app
/// and the health routes on one socket instead of standing up a second
/// listener that k8s can't reach.
#[cfg(feature = "server")]
fn main() {
    use dioxus::prelude::{serve, DioxusRouterExt, ServeConfig};

    serve(|| async {
        let router = axum::Router::new()
            .serve_dioxus_application(ServeConfig::new(), App)
            .merge(common::health_router("web-ui")?);
        Ok(router)
    });
}

/// The WASM client build: Dioxus decides web vs server at build time via the
/// enabled feature, and the plain `dioxus::launch` form is correct here — the
/// custom-server path above only applies to the native server binary.
#[cfg(not(feature = "server"))]
fn main() {
    dioxus::launch(App);
}
