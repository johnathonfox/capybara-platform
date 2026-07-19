//! Hot-reloaded prompt files (design doc Component 1). Prompts are DATA —
//! loaded from `*.md` files under a configured directory, never a Rust
//! string literal.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

struct PromptEntry {
    text: String,
}

/// Loads `*.md` prompt files from a directory, keyed by file stem (e.g.
/// `analyst_technical.md` -> role `"analyst_technical"`).
pub struct PromptStore {
    entries: Mutex<HashMap<String, PromptEntry>>,
}

impl PromptStore {
    /// Scans `dir` once for `*.md` files. A nonexistent/unreadable `dir`
    /// yields an empty store (with a warn) rather than panicking — the
    /// caller decides whether a missing prompt is fatal.
    pub fn load(dir: impl AsRef<Path>) -> Self {
        let dir = dir.as_ref();
        let mut entries = HashMap::new();

        match std::fs::read_dir(dir) {
            Ok(read_dir) => {
                for dir_entry in read_dir.flatten() {
                    let path = dir_entry.path();
                    if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
                        continue;
                    }
                    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    let Ok(text) = std::fs::read_to_string(&path) else {
                        continue;
                    };
                    entries.insert(stem.to_string(), PromptEntry { text });
                }
            }
            Err(error) => {
                tracing::warn!(
                    dir = %dir.display(),
                    %error,
                    "AGENT_PROMPTS_DIR is missing or unreadable; starting with an empty PromptStore"
                );
            }
        }

        Self {
            entries: Mutex::new(entries),
        }
    }

    /// `PromptStore::load` against `AGENT_PROMPTS_DIR`
    /// (default `services/agent-runner/prompts`).
    pub fn from_env() -> Self {
        let dir = common::config::env_or("AGENT_PROMPTS_DIR", "services/agent-runner/prompts");
        Self::load(dir)
    }

    /// Returns the prompt text for `role`. `None` if `role` was never
    /// present at load time.
    pub fn get(&self, role: &str) -> Option<String> {
        let entries = self.entries.lock().unwrap();
        entries.get(role).map(|entry| entry.text.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn unique_temp_dir(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "agent-runner-prompts-test-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn load_reads_every_md_file_keyed_by_stem() {
        let dir = unique_temp_dir("load-basic");
        std::fs::write(dir.join("analyst_technical.md"), "be a technical analyst").unwrap();
        std::fs::write(dir.join("debate_bull.md"), "argue the bull case").unwrap();
        std::fs::write(dir.join("ignore_me.txt"), "not a prompt").unwrap();

        let store = PromptStore::load(&dir);

        assert_eq!(
            store.get("analyst_technical"),
            Some("be a technical analyst".to_string())
        );
        assert_eq!(
            store.get("debate_bull"),
            Some("argue the bull case".to_string())
        );
        assert_eq!(store.get("ignore_me"), None);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn get_returns_none_for_a_role_with_no_prompt_file() {
        let dir = unique_temp_dir("missing-role");
        std::fs::write(dir.join("known.md"), "text").unwrap();

        let store = PromptStore::load(&dir);

        assert_eq!(store.get("unknown_role"), None);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_of_a_nonexistent_dir_yields_an_empty_store_without_panicking() {
        let dir =
            std::env::temp_dir().join("agent-runner-prompts-test-does-not-exist-at-all-12345");
        std::fs::remove_dir_all(&dir).ok(); // ensure it really doesn't exist

        let store = PromptStore::load(&dir);

        assert_eq!(store.get("anything"), None);
    }
}
