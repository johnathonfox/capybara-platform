//! O-3a's load-bearing property, at the socket: `/healthz` answers 200 while
//! boot is still pending.
//!
//! Its own test binary, because `health_router` installs the process-global
//! Prometheus recorder and there can only be one of those per process.
//!
//! Written against a real `TcpStream` rather than a `Router`, deliberately. The
//! bug this guards against is an ordering bug — `boot().await` before `bind()`
//! — and every in-process router test passes just as happily with the order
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
