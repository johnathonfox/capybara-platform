//! Server-only: ensure a browser cannot be tricked into making a mutating
//! server-function call from another origin.
//!
//! This is the outer of the two layers in front of every mutating server
//! function; core-api's CSRF check is the inner one. It exists because
//! `dioxus-fullstack-0.7.9/src/magic.rs:542-551` decodes a server-function
//! body with `serde_json::from_slice` and **no `Content-Type` check**, so a
//! cross-site `<form enctype="text/plain">` carrying a JSON-shaped body is a
//! CORS-simple request — never preflighted — that web-ui will happily parse.
//! `SameSite=Strict` does not save us: it is same-*site*, not same-*origin*,
//! and `deploy/k8s/base/ingress.yaml` declares no `host:` rule. The guard
//! defeats that cross-site attack by checking what a *browser* reports about
//! where the request came from; it is not a general authenticity check — a
//! direct non-browser client (curl, a script) can simply send its own
//! `Sec-Fetch-Site: same-origin` header and pass, but such a caller has no
//! session cookie either, so it still falls through to core-api's credential
//! check.
//!
//! Deny is the default. Every legitimate caller of these functions is this
//! app's own page in a browser new enough to send `Sec-Fetch-Site`; anything
//! that cannot prove where it came from is refused.
//!
//! `WEB_UI_PUBLIC_ORIGIN` (one origin, or several comma-separated) is
//! consulted only by the `Origin` fallback below, for requests that carry no
//! `Sec-Fetch-Site`. That is not only old browsers: **browsers send
//! `Sec-Fetch-*` only to secure contexts (HTTPS or localhost)**, so a
//! deployment served over plain `http://` on a LAN name (the paper host,
//! `http://capybara-paper.local`) gets no `Sec-Fetch-Site` at all and every
//! sign-in and setup call is refused unless that deployment's origins are set
//! here. Unset, the fallback denies every input rather than falling open.
#![cfg(feature = "server")]

use dioxus::prelude::dioxus_fullstack::FullstackContext;
use dioxus::prelude::ServerFnError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// A fixed, non-identifying reason. It is logged, never returned to the
    /// caller — a forged request learns nothing about why it failed.
    Deny(&'static str),
}

/// Pure origin decision.
///
/// `sec_fetch_site` and `origin` are the inbound header values;
/// `expected_origin` is this deployment's public origin
/// (`WEB_UI_PUBLIC_ORIGIN`), which is only consulted on the legacy path.
///
/// `same-site` is denied alongside `cross-site`: the session cookie is
/// `SameSite=Strict`, which a sibling subdomain satisfies, so a same-site
/// request would arrive fully authenticated.
pub fn check(
    sec_fetch_site: Option<&str>,
    origin: Option<&str>,
    expected_origin: Option<&str>,
) -> Verdict {
    match sec_fetch_site {
        Some("same-origin") => Verdict::Allow,
        // Present but not same-origin — cross-site, same-site, none, or a
        // value this build does not know. All refused.
        Some(_) => Verdict::Deny("sec-fetch-site not same-origin"),
        // Legacy path: no Sec-Fetch-Site. Fall back to an exact Origin match,
        // which requires the deployment to have declared its own origin.
        None => match (origin, expected_origin) {
            (Some(o), Some(expected)) if origin_listed(o, expected) => Verdict::Allow,
            (Some(_), Some(_)) => Verdict::Deny("origin mismatch"),
            (Some(_), None) => Verdict::Deny("no configured origin to compare"),
            (None, _) => Verdict::Deny("no origin evidence"),
        },
    }
}

/// `expected` may list several origins, comma-separated, because one host is
/// reachable under several names on a LAN (`http://capybara-paper.local`,
/// `http://192.168.146.111`). Each entry must match exactly: scheme, host and
/// port; no wildcards, no prefix matching.
fn origin_listed(origin: &str, expected: &str) -> bool {
    expected
        .split(',')
        .map(str::trim)
        .any(|e| !e.is_empty() && e == origin)
}

/// Read the inbound headers and enforce [`check`]. Call this as the first
/// statement of every mutating `#[server]` function.
///
/// The error crossing back to the browser is a fixed string with no detail:
/// the reason goes to the server log only.
pub fn require_same_origin(function: &'static str) -> Result<(), ServerFnError> {
    let (sec_fetch_site, origin) = match FullstackContext::current() {
        Some(ctx) => {
            let parts = ctx.parts_mut();
            let get = |name: &str| {
                parts
                    .headers
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string)
            };
            (get("sec-fetch-site"), get("origin"))
        }
        // No request context at all (SSR pre-render, a direct call in a test
        // harness). Nothing to prove, so nothing is allowed.
        None => (None, None),
    };

    let expected = std::env::var("WEB_UI_PUBLIC_ORIGIN")
        .ok()
        .filter(|s| !s.is_empty());

    match check(
        sec_fetch_site.as_deref(),
        origin.as_deref(),
        expected.as_deref(),
    ) {
        Verdict::Allow => Ok(()),
        Verdict::Deny(reason) => {
            // `reason` is one of this module's own static strings and the
            // function name is a literal — neither interpolates a header
            // value, so a forged Origin can never be reflected into the log.
            tracing::warn!(function, reason, "rejected cross-origin server-fn call");
            Err(ServerFnError::new("request rejected"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OURS: Option<&str> = Some("https://capy.example");

    #[test]
    fn same_origin_fetch_is_allowed_without_any_config() {
        // The common path: a modern browser calling our own server fn. No
        // WEB_UI_PUBLIC_ORIGIN needed.
        assert_eq!(check(Some("same-origin"), None, None), Verdict::Allow);
        assert_eq!(
            check(Some("same-origin"), Some("https://capy.example"), OURS),
            Verdict::Allow
        );
    }

    #[test]
    fn cross_site_and_same_site_are_denied() {
        // same-site is denied too: SameSite=Strict cookies are same-SITE, so a
        // sibling subdomain would otherwise carry a valid session.
        assert!(matches!(
            check(Some("cross-site"), None, None),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            check(Some("same-site"), None, None),
            Verdict::Deny(_)
        ));
    }

    #[test]
    fn a_top_level_navigation_is_denied() {
        // `none` means a user-typed URL or bookmark. A server function is
        // never invoked that way, so it is a forged request.
        assert!(matches!(check(Some("none"), None, None), Verdict::Deny(_)));
    }

    #[test]
    fn an_unknown_sec_fetch_site_value_is_denied() {
        assert!(matches!(check(Some(""), None, None), Verdict::Deny(_)));
        assert!(matches!(
            check(Some("Same-Origin"), None, None),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            check(Some("whatever"), None, None),
            Verdict::Deny(_)
        ));
    }

    #[test]
    fn without_sec_fetch_site_a_matching_origin_is_allowed() {
        assert_eq!(
            check(None, Some("https://capy.example"), OURS),
            Verdict::Allow
        );
    }

    #[test]
    fn without_sec_fetch_site_a_mismatched_origin_is_denied() {
        assert!(matches!(
            check(None, Some("https://evil.example"), OURS),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            check(None, Some("https://capy.example.evil.com"), OURS),
            Verdict::Deny(_)
        ));
        assert!(matches!(check(None, Some("null"), OURS), Verdict::Deny(_)));
    }

    #[test]
    fn a_listed_origin_is_allowed_and_only_exact_entries_match() {
        let list = Some("http://capybara-paper.local, http://192.168.146.111");
        assert_eq!(
            check(None, Some("http://capybara-paper.local"), list),
            Verdict::Allow
        );
        assert_eq!(
            check(None, Some("http://192.168.146.111"), list),
            Verdict::Allow
        );
        for bad in [
            "http://capybara-paper.local:8080",
            "https://capybara-paper.local",
            "http://192.168.146.11",
            "http://capybara-paper.local.evil.com",
            "",
        ] {
            assert!(
                matches!(check(None, Some(bad), list), Verdict::Deny(_)),
                "{bad}"
            );
        }
        // Empty entries never match an empty Origin.
        assert!(matches!(
            check(None, Some(""), Some(",,")),
            Verdict::Deny(_)
        ));
    }

    #[test]
    fn a_request_that_proves_nothing_is_denied() {
        // No Sec-Fetch-Site and no Origin: curl, a script, or a browser too
        // old to be trusted. Deny — every legitimate caller of these server
        // functions is our own page in a modern browser.
        assert!(matches!(check(None, None, OURS), Verdict::Deny(_)));
        assert!(matches!(check(None, None, None), Verdict::Deny(_)));
        // Origin present but we have no configured origin to compare against.
        assert!(matches!(
            check(None, Some("https://capy.example"), None),
            Verdict::Deny(_)
        ));
    }
}
