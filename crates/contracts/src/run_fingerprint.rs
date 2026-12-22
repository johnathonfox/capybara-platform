//! What produced an agent run: for each model role, a stable id over its
//! prompt and model settings, and a hash of what it read. agent-runner
//! computes it (`llm::fingerprint`), core-api stores it beside the run
//! (`fingerprint JSONB`), so results can be grouped by the exact agent that
//! made them without anyone bumping a number by hand.
//!
//! Group by a ROLE's `id`, not by the whole run: which roles run can depend
//! on the data (no news, no news analyst).
//!
//! It cannot see code: a change to how a snapshot is built or rendered leaves
//! every `id` as it was. The sweep's `watch_sweeps.version` still records
//! that half (`core-api::watch::sweep::VERSION`).

use serde::{Deserialize, Serialize};

/// The scheme's version. Bump it when what goes into `id` changes: ids from
/// different versions are never comparable.
pub const SCHEME: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunFingerprint {
    pub scheme: u8,
    /// Each distinct definition that answered, in the order first used. A
    /// role appears twice only if its prompt or settings changed mid-run.
    pub roles: Vec<RoleFingerprint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleFingerprint {
    /// The call's label, e.g. `watch_sweep`.
    pub role: String,
    /// 16 hex digits over every field below except `input` and `calls`, and
    /// the role: the key to group by.
    pub id: String,
    /// SHA-256 of the prompt: the system prompt and any system messages.
    pub prompt: String,
    /// The model that answered, as the vendor named it.
    pub model: String,
    pub tier: String,
    /// As sent, after the router's token floor.
    pub max_tokens: u32,
    /// A decimal string.
    pub temperature: String,
    /// SHA-256 of what the role read on its first call.
    pub input: String,
    /// Calls that answered under this definition: over 1 means a retry.
    pub calls: u32,
}
