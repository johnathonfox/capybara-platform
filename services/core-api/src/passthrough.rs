//! Reading another service's own status report, for routes that pass it
//! through (gap #56's `/feeds`, gaps #74/#75's `/ideas/worker` and
//! `/ideas/scout`). core-api never parses those services' settings itself
//! (F-15); it asks them.
//!
//! One bounded client shape: short timeouts, no redirects, and a body cap,
//! so a wedged or misdirected peer costs a request a few seconds at most and
//! can never stream an unbounded body into core-api.

use std::time::Duration;

/// Timeouts and no redirects. A redirect would let a misconfigured URL send
/// the request somewhere it was never meant to go.
pub fn bounded_client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .connect_timeout(Duration::from_secs(1))
        .redirect(reqwest::redirect::Policy::none())
        .build()
}

/// The body of `GET url`, or `None` on any failure: unreachable, a non-2xx
/// status (a redirect included), or a body over `max_body` bytes. `what`
/// names the report in the warning; nothing of the peer's answer is logged.
pub async fn fetch_body(
    http: &reqwest::Client,
    url: &str,
    max_body: usize,
    what: &'static str,
) -> Option<Vec<u8>> {
    let resp = match http.get(url).send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                what,
                kind = if e.is_timeout() { "timeout" } else { "connect" },
                "status report read failed"
            );
            return None;
        }
    };
    if !resp.status().is_success() {
        tracing::warn!(
            what,
            status = resp.status().as_u16(),
            "status report read refused"
        );
        return None;
    }
    if resp.content_length().is_some_and(|n| n as usize > max_body) {
        tracing::warn!(what, "status report body over the cap");
        return None;
    }
    let mut resp = resp;
    let mut body = Vec::new();
    loop {
        match resp.chunk().await {
            Ok(Some(c)) => {
                body.extend_from_slice(&c);
                if body.len() > max_body {
                    tracing::warn!(what, "status report body over the cap");
                    return None;
                }
            }
            Ok(None) => break,
            Err(_) => return None,
        }
    }
    Some(body)
}
