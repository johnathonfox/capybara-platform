//! CSRF exemption: server-to-server webhooks carry no cookies, so a
//! double-submit check can never pass and must not run (LESSONS §7). Paths
//! whose prefix is in the configured allow-list bypass the CSRF stage.

/// True if `path` starts with any non-empty prefix in `prefixes`.
pub fn is_csrf_exempt(path: &str, prefixes: &[String]) -> bool {
    prefixes
        .iter()
        .any(|p| !p.is_empty() && path.starts_with(p.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exempt_matches_prefix() {
        let p = vec!["/webhooks/".to_string()];
        assert!(is_csrf_exempt("/webhooks/plaid", &p));
        assert!(!is_csrf_exempt("/orders", &p));
    }
    #[test]
    fn empty_prefixes_exempt_nothing() {
        assert!(!is_csrf_exempt("/anything", &[]));
    }
    #[test]
    fn empty_prefix_string_is_ignored() {
        let p = vec![String::new()];
        assert!(!is_csrf_exempt("/x", &p));
    }
}
