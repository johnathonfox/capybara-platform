use web_ui::app::App;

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

    // Before `serve`, which never returns and owns the runtime. Every other
    // service gets shutdown from `common::run_service`, wired into the
    // `axum::serve` call it owns; this binary hands its listener to Dioxus and
    // has no such call, so it needs the standalone form. Without it web-ui is
    // PID 1 with no SIGTERM handler: the signal is dropped outright and the pod
    // sits out its full 30s grace period before being SIGKILLed on every
    // deploy. See `common::exit_on_shutdown_signal` — it exits rather than
    // draining, which for a page render is the right side of the trade.
    common::exit_on_shutdown_signal("web-ui");

    serve(|| async {
        let router = axum::Router::new()
            .serve_dioxus_application(ServeConfig::new(), App)
            .merge(common::health_router("web-ui")?)
            .layer(axum::middleware::map_response(
                web_ui::server::headers::add_security_headers,
            ));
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
