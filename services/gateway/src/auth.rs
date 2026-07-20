//! WS auth: forward the client's session cookie to core-api GET /auth/me. Auth
//! stays centralized in slice F; the gateway learns only pass/fail. The cookie
//! is never logged.

use reqwest::header::COOKIE;

/// True iff core-api accepts the forwarded session cookie (200). Any transport
/// error or non-2xx → false (fail closed).
pub async fn authenticate(
    client: &reqwest::Client,
    core_api_url: &str,
    cookie_header: &str,
) -> bool {
    let url = format!("{}/auth/me", core_api_url.trim_end_matches('/'));
    match client.get(url).header(COOKIE, cookie_header).send().await {
        Ok(resp) => resp.status().is_success(),
        Err(_) => false,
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
