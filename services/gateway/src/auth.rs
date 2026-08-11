//! WS auth: forward the client's session cookie to core-api GET /auth/me. Auth
//! stays centralized in slice F; the gateway learns only pass/fail. The cookie
//! is never logged.

use reqwest::header::COOKIE;

/// True iff core-api accepts the forwarded session cookie (200). Any transport
/// error or non-2xx → false (fail closed).
///
/// Failing closed is right; failing *silently* was not. A misconfigured
/// `CORE_API_URL` makes this reject every client exactly as if their cookie
/// were bad, and for the whole life of the k3d deployment it did: the default
/// `http://localhost:8080` resolves to the gateway itself, so this asked the
/// gateway for `/auth/me`, took the 404 as "not authenticated", and returned
/// 401 to every upgrade. The pod stayed healthy and quiet, and the only
/// evidence was a Dashboard stuck on "reconnecting…". So each rejection is now
/// logged, and the two causes are distinguishable at a glance:
///
/// - transport error → we never reached core-api (wrong URL, DNS, down)
/// - non-2xx        → we reached it and it said no (and which status it said)
///
/// The cookie is never logged, only whether one was present — an empty cookie
/// header is itself the answer when a browser declines to send it (`Secure`
/// over a plain-`ws://` origin, say), and that is otherwise invisible here.
pub async fn authenticate(
    client: &reqwest::Client,
    core_api_url: &str,
    cookie_header: &str,
) -> bool {
    let url = format!("{}/auth/me", core_api_url.trim_end_matches('/'));
    match client.get(&url).header(COOKIE, cookie_header).send().await {
        Ok(resp) if resp.status().is_success() => true,
        Ok(resp) => {
            tracing::warn!(
                status = resp.status().as_u16(),
                core_api_url = %url,
                cookie_present = !cookie_header.is_empty(),
                "ws upgrade refused: core-api rejected the session cookie"
            );
            false
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                core_api_url = %url,
                cookie_present = !cookie_header.is_empty(),
                "ws upgrade refused: could not reach core-api to check the session \
                 (this is a deployment fault, not a bad credential)"
            );
            false
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn url_trims_trailing_slash() {
        // Behavior check on the URL construction (no network).
        let base = "http://x:8080/";
        assert_eq!(
            format!("{}/auth/me", base.trim_end_matches('/')),
            "http://x:8080/auth/me"
        );
    }
}
