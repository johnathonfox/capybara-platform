//! Computes `contracts::run_fingerprint` from the calls a run really made.
//! `BudgetedProvider` feeds it, below the router, so it sees each request as
//! sent (token floor applied) and the model that answered.
//!
//! Hashes only: no prompt or input text is kept.

use contracts::run_fingerprint::{RoleFingerprint, RunFingerprint, SCHEME};
use sha2::{Digest, Sha256};

use crate::types::{role_str, CompletionRequest, ModelId, Role, Tier};

/// SHA-256 over length-prefixed parts, so no two different lists of parts
/// hash the same bytes.
fn hash<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_be_bytes());
        h.update(p.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn tier_str(t: Tier) -> &'static str {
    match t {
        Tier::Frontier => "frontier",
        Tier::Cheap => "cheap",
    }
}

fn of(req: &CompletionRequest, model: &ModelId) -> RoleFingerprint {
    let system_messages = req.messages.iter().filter(|m| m.role == Role::System);
    let prompt = hash(
        std::iter::once(req.system.as_str()).chain(system_messages.map(|m| m.content.as_str())),
    );
    let input = hash(
        req.messages
            .iter()
            .filter(|m| m.role != Role::System)
            .flat_map(|m| [role_str(m.role), m.content.as_str()]),
    );
    let tier = tier_str(req.tier);
    let max_tokens = req.max_tokens.to_string();
    // Normalized: 0 and 0.0 are the same setting.
    let temperature = req.temperature.normalize().to_string();
    let mut id = hash([
        SCHEME.to_string().as_str(),
        &req.label,
        &prompt,
        &model.0,
        tier,
        &max_tokens,
        &temperature,
    ]);
    id.truncate(16);
    RoleFingerprint {
        role: req.label.clone(),
        id,
        prompt,
        model: model.0.clone(),
        tier: tier.to_string(),
        max_tokens: req.max_tokens,
        temperature,
        input,
        calls: 1,
    }
}

/// Add an answered call to the run's record.
pub(crate) fn record(roles: &mut Vec<RoleFingerprint>, req: &CompletionRequest, model: &ModelId) {
    let f = of(req, model);
    match roles.iter_mut().find(|r| r.id == f.id) {
        Some(seen) => seen.calls = seen.calls.saturating_add(1),
        None => roles.push(f),
    }
}

/// `None` when no call answered: there is nothing to identify.
pub(crate) fn finish(roles: &[RoleFingerprint]) -> Option<RunFingerprint> {
    (!roles.is_empty()).then(|| RunFingerprint {
        scheme: SCHEME,
        roles: roles.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Message;
    use rust_decimal::Decimal;

    fn req() -> CompletionRequest {
        CompletionRequest {
            tier: Tier::Cheap,
            system: "read the desk".into(),
            messages: vec![Message::user("snapshot one")],
            max_tokens: 1200,
            temperature: Decimal::ZERO,
            label: "watch_sweep".into(),
        }
    }

    fn model() -> ModelId {
        ModelId("claude-haiku-5-5".into())
    }

    /// The stored ids are compared across deploys, so the scheme is pinned:
    /// if this fails, bump `SCHEME` rather than editing the value alone.
    #[test]
    fn the_id_is_pinned() {
        assert_eq!(of(&req(), &model()).id, "2a579fb06a943335");
    }

    #[test]
    fn the_id_ignores_the_input_and_the_input_hash_ignores_the_prompt() {
        let a = of(&req(), &model());
        let mut r = req();
        r.messages = vec![Message::user("snapshot two")];
        let b = of(&r, &model());
        assert_eq!(a.id, b.id);
        assert_ne!(a.input, b.input);
        let mut r = req();
        r.system.push('.');
        let c = of(&r, &model());
        assert_ne!(a.id, c.id);
        assert_eq!(a.input, c.input);
    }

    #[test]
    fn every_setting_changes_the_id() {
        let base = of(&req(), &model()).id;
        let changes: [fn(&mut CompletionRequest); 5] = [
            |r| r.label = "watch_review".into(),
            |r| r.tier = Tier::Frontier,
            |r| r.max_tokens = 2048,
            |r| r.temperature = Decimal::new(2, 1),
            |r| r.messages.push(Message::system("and be brief")),
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut r = req();
            change(&mut r);
            assert_ne!(of(&r, &model()).id, base, "change {i}");
        }
        assert_ne!(of(&req(), &ModelId("other".into())).id, base);
    }

    #[test]
    fn moving_text_between_the_system_prompt_and_a_system_message_is_a_change() {
        let mut a = req();
        a.system = "ab".into();
        a.messages.push(Message::system("c"));
        let mut b = req();
        b.system = "a".into();
        b.messages.push(Message::system("bc"));
        assert_ne!(of(&a, &model()).prompt, of(&b, &model()).prompt);
    }
}
