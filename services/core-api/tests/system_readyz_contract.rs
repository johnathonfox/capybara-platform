//! Gap #46: core-api's health fan-out decodes the body every service's
//! `/readyz` actually sends. Its own binary: `common::health_router` installs
//! the process-global Prometheus recorder once.

use axum::{body::Body, http::Request};
use core_api::system::{probe, Target};
use tower::ServiceExt;

#[tokio::test]
async fn the_real_readyz_body_is_read_as_ready_with_its_clock() {
    let app = common::server::health_router("contract-test").unwrap();
    // The real handler, in-process: what does it send?
    let resp = app
        .clone()
        .oneshot(Request::get("/readyz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(body["clock"]["state"].is_string(), "{body}");

    // And the probe reads that same router over HTTP.
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app.into_make_service()).await.unwrap() });
    let client = reqwest::Client::new();
    let row = probe(
        &client,
        &Target {
            name: "contract-test".into(),
            base: format!("http://{addr}"),
        },
    )
    .await;
    // Ready, or clock_skew while the monitor has no sample: never unrecognized.
    assert_ne!(row.status, "unrecognized", "{status} {body}");
    assert!(!row.name_mismatch, "{row:?}");
    assert!(row.clock.is_some());
}
