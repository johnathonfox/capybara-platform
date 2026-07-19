//! CI boundary test (design doc: "a CI test asserts no other crate imports
//! it"). Enforces CLAUDE.md's "Do not ... call any LLM from anywhere except
//! agent-runner": parses the workspace member list and each member's own
//! `Cargo.toml`, asserting only `services/agent-runner` (and `crates/llm`
//! itself) declares a dependency on `llm`. Deliberately simple, line-based
//! string matching — this is a CI guardrail, not a TOML-semantics library.

use std::fs;
use std::path::Path;

const ALLOWED_DEPENDENTS: &[&str] = &["crates/llm", "services/agent-runner"];

#[test]
fn only_agent_runner_depends_on_llm() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root_manifest = fs::read_to_string(workspace_root.join("Cargo.toml"))
        .expect("read workspace root Cargo.toml");
    let members = parse_members(&root_manifest);
    assert!(
        members.contains(&"crates/llm".to_string()),
        "crates/llm must be a workspace member for this test to mean anything"
    );

    let mut violators = Vec::new();
    for member in &members {
        if ALLOWED_DEPENDENTS.contains(&member.as_str()) {
            continue;
        }
        let manifest_path = workspace_root.join(member).join("Cargo.toml");
        let contents = fs::read_to_string(&manifest_path)
            .unwrap_or_else(|e| panic!("read {}: {e}", manifest_path.display()));
        if depends_on_llm(&contents) {
            violators.push(member.clone());
        }
    }

    assert!(
        violators.is_empty(),
        "crates/services depending on `llm` outside agent-runner: {violators:?} \
         (CLAUDE.md: LLM code/calls only from agent-runner)"
    );
}

/// Crude line-based parse of `members = [...]` — sufficient for this
/// workspace's simple one-quoted-path-per-line format (see root Cargo.toml).
fn parse_members(cargo_toml: &str) -> Vec<String> {
    let start = cargo_toml
        .find("members = [")
        .expect("workspace members array");
    let rest = &cargo_toml[start..];
    let end = rest.find(']').expect("workspace members array must close");
    rest[..end]
        .lines()
        .filter_map(|line| {
            let line = line.trim().trim_end_matches(',');
            let line = line.trim_matches('"');
            if line.is_empty() || line.starts_with("members") {
                None
            } else {
                Some(line.to_string())
            }
        })
        .collect()
}

/// A dependency line always starts the (trimmed) line with the exact crate
/// name, e.g. `llm = { path = "../../crates/llm" }` or `llm.workspace = true`.
fn depends_on_llm(cargo_toml_contents: &str) -> bool {
    cargo_toml_contents.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.starts_with("llm ") || trimmed.starts_with("llm=") || trimmed.starts_with("llm.")
    })
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn depends_on_llm_matches_a_path_dependency_line() {
        assert!(depends_on_llm("llm = { path = \"../../crates/llm\" }"));
    }

    #[test]
    fn depends_on_llm_does_not_match_an_unrelated_dependency() {
        assert!(!depends_on_llm(
            "bus = { path = \"../bus\" }\ntokio = { workspace = true }"
        ));
    }

    #[test]
    fn depends_on_llm_does_not_false_positive_on_a_substring_crate_name() {
        // A hypothetical "llm-utils" crate must not trip this check.
        assert!(!depends_on_llm("llm-utils = { path = \"../llm-utils\" }"));
    }

    #[test]
    fn parse_members_extracts_every_quoted_path() {
        let toml = r#"
[workspace]
members = [
    "crates/contracts",
    "crates/llm",
    "services/agent-runner",
]
"#;
        let members = parse_members(toml);
        assert_eq!(
            members,
            vec![
                "crates/contracts".to_string(),
                "crates/llm".to_string(),
                "services/agent-runner".to_string(),
            ]
        );
    }
}
