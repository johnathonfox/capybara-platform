//! CI boundary test (PLAN B3). CLAUDE.md: only feed handlers and batch jobs
//! touch vendors; bots, agents and the web never do. Two rules:
//!
//! 1. Only `crates/context-sources` may depend on the operator's vendor
//!    clients `massive-rs`, `finnhub-client-rs` and `fred-client-rs`.
//!    (`alpaca-rs-client` predates this crate and is used by core-api and the
//!    feed handlers, so it is not policed here.)
//! 2. Only the batch jobs `services/idea-scout` (idea context),
//!    `tools/universe-facts` (nightly reference data, #226),
//!    `services/scanner` (Massive's whole-market snapshot, #228) and
//!    `services/index-watch` (the index watch, DECISIONS 44) may depend
//!    on `context-sources`. agent-runner in particular must not: it reads
//!    context from core-api, never from a vendor.
//!
//! Same deliberately simple line-based parse as `crates/llm/tests/boundary.rs`.

use std::fs;
use std::path::Path;

const VENDOR_CRATES: &[&str] = &["massive-rs", "finnhub-client-rs", "fred-client-rs"];
const VENDOR_ALLOWED: &[&str] = &["crates/context-sources"];
const SOURCES_ALLOWED: &[&str] = &[
    "crates/context-sources",
    "services/idea-scout",
    "tools/universe-facts",
    "services/scanner",
    // DECISIONS 44: the index watch, a batch job like idea-scout.
    "services/index-watch",
];

fn workspace_root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn members() -> Vec<String> {
    let root = fs::read_to_string(workspace_root().join("Cargo.toml")).expect("root Cargo.toml");
    parse_members(&root)
}

fn manifest(member: &str) -> String {
    let p = workspace_root().join(member).join("Cargo.toml");
    fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

#[test]
fn only_context_sources_depends_on_vendor_clients() {
    let members = members();
    assert!(members.iter().any(|m| m == "crates/context-sources"));
    let violators: Vec<String> = members
        .iter()
        .filter(|m| !VENDOR_ALLOWED.contains(&m.as_str()))
        .flat_map(|m| {
            let text = manifest(m);
            VENDOR_CRATES
                .iter()
                .filter(move |c| depends_on(&text, c))
                .map(move |c| format!("{m} -> {c}"))
        })
        .collect();
    assert!(
        violators.is_empty(),
        "vendor clients used outside crates/context-sources: {violators:?}"
    );
}

#[test]
fn only_idea_scout_depends_on_context_sources() {
    let violators: Vec<String> = members()
        .into_iter()
        .filter(|m| !SOURCES_ALLOWED.contains(&m.as_str()))
        .filter(|m| depends_on(&manifest(m), "context-sources"))
        .collect();
    assert!(
        violators.is_empty(),
        "context-sources used outside idea-scout: {violators:?}"
    );
}

/// Line-based parse of `members = [...]`, one quoted path per line.
fn parse_members(cargo_toml: &str) -> Vec<String> {
    let start = cargo_toml
        .find("members = [")
        .expect("workspace members array");
    let rest = &cargo_toml[start..];
    let end = rest.find(']').expect("members array must close");
    rest[..end]
        .lines()
        .filter_map(|line| {
            let line = line.trim().trim_end_matches(',').trim_matches('"');
            (!line.is_empty() && !line.starts_with("members")).then(|| line.to_string())
        })
        .collect()
}

/// A dependency line starts (trimmed) with the crate name followed by a
/// space, `=` or `.` — `massive-rs = "0.3"`, `massive-rs.workspace = true`.
fn depends_on(cargo_toml: &str, krate: &str) -> bool {
    cargo_toml.lines().any(|line| {
        let t = line.trim();
        t.strip_prefix(krate)
            .is_some_and(|rest| rest.starts_with([' ', '=', '.']))
    })
}

#[test]
fn depends_on_matches_dependency_lines_only() {
    assert!(depends_on(
        "massive-rs = { workspace = true }",
        "massive-rs"
    ));
    assert!(depends_on("  massive-rs.workspace = true", "massive-rs"));
    assert!(depends_on(
        "context-sources = { path = \"../../crates/context-sources\" }",
        "context-sources"
    ));
    assert!(!depends_on("# massive-rs is not used here", "massive-rs"));
    assert!(!depends_on("massive-rs-extra = \"1\"", "massive-rs"));
    assert!(!depends_on("name = \"context-sources\"", "context-sources"));
}
