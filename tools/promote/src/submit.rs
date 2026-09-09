//! `--submit`: POST the finished `PromotionReport` to core-api's registry.
//! Synchronous (`reqwest::blocking`) — `tools/promote` runs one CLI
//! invocation end to end; there is no reason to pull in an async runtime for
//! a single outbound call.

use promotion::report::PromotionReport;

#[derive(Debug, thiserror::Error)]
pub enum SubmitError {
    #[error("http: {0}")]
    Http(#[from] reqwest::Error),
    #[error("registry returned {0}: {1}")]
    Status(u16, String),
}

/// POST the report to `{base_url}/strategies/{spec_id}/versions/{version}/promotion`,
/// bearer-authenticated — mirrors bot-runtime's `HttpCoreApiClient` auth
/// pattern (Slice L).
pub fn submit_report(
    base_url: &str,
    spec_id: &str,
    version: i32,
    token: &str,
    report: &PromotionReport,
) -> Result<(), SubmitError> {
    let url = format!(
        "{}/strategies/{spec_id}/versions/{version}/promotion",
        base_url.trim_end_matches('/')
    );
    let client = reqwest::blocking::Client::new();
    let resp = client.post(&url).bearer_auth(token).json(report).send()?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().unwrap_or_default();
        return Err(SubmitError::Status(status.as_u16(), text));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use promotion::check::{GateReport, Verdict};
    use promotion::geometry::RecomputedMetrics;
    use promotion::report::BacktestSummary;
    use rust_decimal::Decimal;

    fn fixture_report() -> PromotionReport {
        PromotionReport {
            spec_id: "promote-golden".to_string(),
            version: Some(1),
            backtest: BacktestSummary {
                sharpe: Decimal::ONE,
                max_drawdown_pct: Decimal::ZERO,
                total_return_pct: Decimal::from(10),
                num_trades: 1,
                exits: Default::default(),
            },
            gate: GateReport {
                recomputed: RecomputedMetrics {
                    risk_reward: Some(Decimal::new(137, 2)),
                    max_loss_per_position_pct: Some(Decimal::ONE),
                    gross_exposure_fraction: Some(Decimal::new(125, 2)),
                    max_gross_exposure_cap: Decimal::ONE,
                    daily_loss_kill_pct: Decimal::from(50),
                    max_drawdown_kill_pct: Decimal::from(50),
                    dca_exposure_usd: None,
                },
                stated: None,
                violations: vec![],
                verdict: Verdict::Pass,
            },
        }
    }

    /// Spins up a real HTTP server on a background OS thread with its OWN
    /// tokio runtime, and drives it from a PLAIN (non-async) `#[test]` using
    /// `reqwest::blocking` on the main thread — deliberately NOT a
    /// `#[tokio::test]`: `reqwest::blocking` manages its own internal
    /// runtime, and calling it from inside an ambient tokio runtime risks a
    /// "cannot start a runtime from within a runtime" panic. Binding the
    /// `TcpListener` synchronously here (before spawning the thread) avoids
    /// any port-selection race.
    fn spawn_stub_server(
        status: axum::http::StatusCode,
    ) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        // tokio 1.x requires the std listener already be non-blocking before
        // `TcpListener::from_std` — otherwise it panics ("Registering a
        // blocking socket with the tokio runtime is unsupported").
        std_listener.set_nonblocking(true).unwrap();
        let addr = std_listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
                let app = axum::Router::new().route(
                    "/strategies/{id}/versions/{version}/promotion",
                    axum::routing::post(move || async move { status }),
                );
                axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    })
                    .await
                    .unwrap();
            });
        });
        // give the background thread a moment to start listening
        std::thread::sleep(std::time::Duration::from_millis(100));
        (addr, handle)
    }

    /// Like `spawn_stub_server`, but the handler captures the incoming
    /// `Authorization` header into a shared slot the test can read after the
    /// call completes — this is what lets the success-path test prove
    /// `submit_report` actually sent `.bearer_auth(token)`, rather than just
    /// ignoring the request (the regression this test guards against: a
    /// handler with no extractors would pass even if `.bearer_auth` were
    /// dropped from `submit_report`).
    fn spawn_stub_server_capturing_auth(
        status: axum::http::StatusCode,
    ) -> (
        std::net::SocketAddr,
        std::thread::JoinHandle<()>,
        std::sync::Arc<std::sync::Mutex<Option<String>>>,
    ) {
        let captured_auth = std::sync::Arc::new(std::sync::Mutex::new(None));
        let captured_for_handler = captured_auth.clone();
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std_listener.set_nonblocking(true).unwrap();
        let addr = std_listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
                let app = axum::Router::new().route(
                    "/strategies/{id}/versions/{version}/promotion",
                    axum::routing::post(move |headers: axum::http::HeaderMap| {
                        let captured = captured_for_handler.clone();
                        async move {
                            if let Some(value) = headers.get(axum::http::header::AUTHORIZATION) {
                                *captured.lock().unwrap() =
                                    Some(value.to_str().unwrap_or_default().to_string());
                            }
                            status
                        }
                    }),
                );
                axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    })
                    .await
                    .unwrap();
            });
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        (addr, handle, captured_auth)
    }

    #[test]
    fn submit_posts_the_report_and_succeeds_on_a_200() {
        let (addr, handle, captured_auth) =
            spawn_stub_server_capturing_auth(axum::http::StatusCode::CREATED);
        let base_url = format!("http://{addr}");
        let result = submit_report(
            &base_url,
            "promote-golden",
            1,
            "test-token",
            &fixture_report(),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            captured_auth.lock().unwrap().as_deref(),
            Some("Bearer test-token"),
            "expected submit_report to send the bearer-auth header"
        );
        handle.join().unwrap();
    }

    #[test]
    fn submit_surfaces_a_non_success_status() {
        let (addr, handle) = spawn_stub_server(axum::http::StatusCode::UNPROCESSABLE_ENTITY);
        let base_url = format!("http://{addr}");
        let result = submit_report(
            &base_url,
            "promote-golden",
            1,
            "test-token",
            &fixture_report(),
        );
        match result {
            Err(SubmitError::Status(422, _)) => {}
            other => panic!("expected Status(422, _), got {other:?}"),
        }
        handle.join().unwrap();
    }
}
