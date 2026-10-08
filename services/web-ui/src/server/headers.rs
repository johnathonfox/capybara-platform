//! Response headers every web-ui response carries (security review,
//! 2026-10-08).
//!
//! The UI has account-wide controls behind one or two clicks (the kill
//! switch, the blotter's per-instrument cancel), so no other page may frame
//! it: a framed copy can be clickjacked into a cancel-all or flatten-all
//! even though the CSRF token is never exposed. Framing is refused twice,
//! with the legacy `X-Frame-Options` and the CSP `frame-ancestors`
//! directive, and nothing else in a CSP is set here: a full policy needs the
//! Dioxus loader's inline script accounted for and is its own change.

use axum::http::header::{HeaderName, HeaderValue};
use axum::response::Response;

/// The headers, as `(name, value)`. Each is set only when the response does
/// not already carry it, so a handler that sets its own wins.
pub const SECURITY_HEADERS: &[(&str, &str)] = &[
    ("x-frame-options", "DENY"),
    ("content-security-policy", "frame-ancestors 'none'"),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "same-origin"),
];

/// `axum::middleware::map_response` body: add [`SECURITY_HEADERS`].
pub async fn add_security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in SECURITY_HEADERS {
        let name = HeaderName::from_static(name);
        if !headers.contains_key(&name) {
            headers.insert(name, HeaderValue::from_static(value));
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    #[tokio::test]
    async fn every_response_refuses_framing() {
        let r = add_security_headers(Response::new(Body::empty())).await;
        assert_eq!(r.headers()["x-frame-options"], "DENY");
        assert_eq!(
            r.headers()["content-security-policy"],
            "frame-ancestors 'none'"
        );
        assert_eq!(r.headers()["x-content-type-options"], "nosniff");
    }

    #[tokio::test]
    async fn a_header_the_handler_set_is_kept() {
        let mut r = Response::new(Body::empty());
        r.headers_mut()
            .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
        let r = add_security_headers(r).await;
        assert_eq!(r.headers()["referrer-policy"], "no-referrer");
    }
}
