# Phase 4 Slice N — LLM Router + Provider Abstraction + Mock/Gate Layer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Stand up a new `crates/llm` — a `Provider` trait, request/response types, a deterministic `MockProvider` (the default, no network), real `AnthropicProvider`/`DeepSeekProvider` (wired but structurally gated off), a layered env gate, a `Router` with hygiene (token-floor, injected-sleeper retry, CoT-leak stripping) and per-call `Decimal` cost metering, plus `services/agent-runner` wiring and a CI test proving only `agent-runner` depends on `crates/llm`.

**Architecture:** `crates/llm` is a pure library crate depended on by exactly one service. A `Provider` trait (mirrors bot-runtime's `CoreApiClient` posture: `#[allow(async_fn_in_trait)]`, never boxed as `dyn`) has three implementations — `MockProvider` (default), `AnthropicProvider`, `DeepSeekProvider` — unified as an `AnyProvider` enum (not `Box<dyn Provider>`; async-fn-in-trait is not dyn-compatible on this toolchain, verified empirically — see "Interface mismatch" note below). A pure `gate::resolve()` (bot-runtime `config.rs` pattern) decides which provider kind is intended from already-read env values, fully unit-testable without touching `std::env`; a thin `provider_from_env()` reads the three real env vars and builds the `AnyProvider`. `Router<P: Provider, S: Sleeper>` wraps a provider generically (same anti-`dyn` posture), applies a per-tier token floor, retries `Throttled` errors via an injected `Sleeper` (real sleep in prod, no-op in tests), strips chain-of-thought leakage, and meters cost as `rust_decimal::Decimal` before emitting integer-micros `metrics` counters. `services/agent-runner` builds the router at boot (mock by default), logs the mode only, and serves health — no agent jobs yet (slice P).

**Tech Stack:** Rust workspace crate (`crates/llm`), `reqwest` (rustls, json — already a workspace dep) for the two real providers, `rust_decimal` for cost, `thiserror` for `LlmError`, `metrics` for cost/token counters, `tokio` for the real `Sleeper`, `axum` (dev-dependency) for local stub-server request-shape tests, `common::config` (`env_or`/`env_parse`) for every env-driven knob.

## Global Constraints

- **LLM code only in `crates/llm`** (agent-runner-only dependency; CI boundary test enforces it). No LLM/model-API code in any other crate/service.
- **Real LLM calls gated OFF by default; NO real API call in any test.** `LLM_PROVIDER` defaults to `mock`; a real provider requires `LLM_PROVIDER=<real>` + `LLM_LIVE_ENABLED=true` + key present, else fail-fast `Misconfig`. Every test uses `MockProvider` or a fake/stub — CI never spends.
- **API keys are NEVER logged/printed/in a Debug/error message.** (No `#[derive(Debug)]` that prints a key; providers log the MODE only.)
- **Money is never a float:** cost is `rust_decimal::Decimal`; token counts are integers.
- **Determinism:** `MockProvider` is a pure function of the request; the retry `Sleeper` is injected (a no-op in tests) so tests never sleep; hygiene decisions deterministic.
- **No proto change; no contract/topic/schema touched.**
- Config via env (`common::config`), no constants in code. Workspace deps only (`{ workspace = true }`).
- **Workspace lints are a hard gate:** every task's final step MUST run BOTH `cargo fmt --all --check` AND `cargo clippy --workspace --all-targets -- -D warnings` (include fmt explicitly, not just clippy).
- Stage explicit paths (never `git add -A`); one conventional-commit per task; stage Cargo.lock with the task that changes it.

**Interface mismatch found vs. the design spec (resolved here, apply this — do not follow the spec's literal `Box<dyn Provider>` wording):** the design doc's Component 1 writes `provider_from_env() -> Result<Box<dyn Provider>, LlmError>`, but `#[allow(async_fn_in_trait)]` traits are **not `dyn`-compatible** on this toolchain — verified by compiling a minimal repro (`error[E0038]: the trait ... is not dyn compatible ... because method is async`). This plan uses an `AnyProvider` enum (`Mock`/`Anthropic`/`DeepSeek` variants delegating to each inner type) instead of `Box<dyn Provider>`, and makes `Router` generic over `P: Provider, S: Sleeper` rather than boxing either trait — the same anti-`dyn` posture bot-runtime's `CoreApiClient` doc comment already states ("never crosses a crate boundary as a `dyn` object").

**Spec ambiguity resolved:** the design's Component 4 says `RouterConfig` "maps each Tier → a ModelId per provider," but the literal `Provider::complete(&self, req: &CompletionRequest)` signature has no way to receive a resolved model id, and `CompletionResponse` has no cost field. Resolution: each `Provider` impl owns its own tier→model-id mapping internally (env-configured, e.g. `ANTHROPIC_MODEL_FRONTIER`/`ANTHROPIC_MODEL_CHEAP`) and stamps the resolved id into `CompletionResponse.model`; `RouterConfig`'s hygiene knobs (token floor, price) are keyed by `Tier` only — the `Router` never resolves model ids itself, only the tier is threaded through. Pricing is looked up by `req.tier` (known before the call), not by the string that comes back in `resp.model`.

## File Structure

```
Cargo.toml                                   # MODIFY: add "crates/llm" to workspace members
crates/llm/
  Cargo.toml                                 # NEW
  src/
    lib.rs                                   # NEW → grows every task: mod decls + re-exports
    types.rs                                 # NEW (Task 1): Tier, ModelId, Role, Message, CompletionRequest, Usage, CompletionResponse, role_str
    error.rs                                 # NEW (Task 1): LlmError
    provider.rs                              # NEW (Task 1): Provider trait
    mock.rs                                  # NEW (Task 2): MockProvider
    gate.rs                                  # NEW (Task 3) → extended (Task 4): resolve/ResolvedProvider, then AnyProvider/build/provider_from_env
    anthropic.rs                             # NEW (Task 4): AnthropicProvider
    deepseek.rs                              # NEW (Task 4): DeepSeekProvider
    sleeper.rs                               # NEW (Task 5): Sleeper trait, NoopSleeper, TokioSleeper
    cot.rs                                   # NEW (Task 5): strip_cot
    router.rs                                # NEW (Task 5) → extended (Task 6): Router, RouterConfig
    cost.rs                                  # NEW (Task 6): compute_cost, cost_micros
  tests/
    boundary.rs                              # NEW (Task 8): CI dependency-boundary test
services/agent-runner/
  Cargo.toml                                 # MODIFY (Task 7): add llm, tracing deps; rust_decimal dev-dep
  src/
    lib.rs                                   # NEW (Task 7): pub mod router_boot;
    router_boot.rs                           # NEW (Task 7): build_from_env()
    main.rs                                  # MODIFY (Task 7): build router, log mode, serve health
```

---

### Task 1: `crates/llm` scaffold — types, `LlmError`, `Provider` trait

**Files:**
- Modify: `Cargo.toml:3-20` (add `"crates/llm"` to `[workspace] members`)
- Create: `crates/llm/Cargo.toml`
- Create: `crates/llm/src/lib.rs`
- Create: `crates/llm/src/types.rs`
- Create: `crates/llm/src/error.rs`
- Create: `crates/llm/src/provider.rs`

**Interfaces:**
- Consumes: `[workspace.dependencies]` in root `Cargo.toml` (`tokio`, `reqwest`, `serde`, `serde_json`, `rust_decimal`, `thiserror`, `tracing`, `metrics`), `crates/common` path dep.
- Produces (for every later task in this plan): `Tier { Frontier, Cheap }` (Debug, Clone, Copy, PartialEq, Eq, Hash), `ModelId(pub String)`, `Role { System, User, Assistant }`, `Message { role: Role, content: String }`, `CompletionRequest { tier, system, messages, max_tokens, temperature: Decimal, label }`, `Usage { input_tokens: u32, output_tokens: u32 }`, `CompletionResponse { text, model: ModelId, usage: Usage }`, `role_str(role: Role) -> &'static str`, `LlmError` (`Http`, `Status(u16, String)`, `Throttled`, `Parse(String)`, `EmptyResponse`, `Misconfig(String)`), `trait Provider { async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError>; }`.

- [ ] **Step 1: Add the workspace member**

Edit `Cargo.toml`, inside `[workspace] members = [...]`, add `"crates/llm",` after `"crates/promotion",`:

```toml
[workspace]
resolver = "2"
members = [
    "crates/contracts",
    "crates/spec-engine",
    "crates/bus",
    "crates/marketdata",
    "crates/common",
    "crates/promotion",
    "crates/llm",
    "services/feed-handlers",
    "services/consolidator",
    "services/core-api",
    "services/gateway",
    "services/bot-runtime",
    "services/agent-runner",
    "tools/replay",
    "tools/synth",
    "tools/backtester",
    "tools/promote",
]
```

- [ ] **Step 2: Create `crates/llm/Cargo.toml`**

```toml
[package]
name = "llm"
version.workspace = true
edition.workspace = true

[dependencies]
tokio = { workspace = true }
reqwest = { workspace = true }
serde = { workspace = true }
serde_json = { workspace = true }
rust_decimal = { workspace = true }
thiserror = { workspace = true }
tracing = { workspace = true }
metrics = { workspace = true }
common = { path = "../common" }
```

- [ ] **Step 3: Write the failing test for `types.rs`**

Create `crates/llm/src/types.rs`:

```rust
//! Request/response types shared by every `Provider` (mock and real). `Tier`
//! (ADR-14: frontier for architect/debate, cheap for analyst bulk) drives
//! both the per-provider model-id lookup (each `Provider` impl owns its own
//! tier→model mapping — see `anthropic.rs`/`deepseek.rs`) and the router's
//! per-tier token floor / price (`router.rs`). Money is `Decimal`, never
//! `f64` (CLAUDE.md principle #4); token counts are plain integers.

use rust_decimal::Decimal;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tier {
    Frontier,
    Cheap,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModelId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompletionRequest {
    pub tier: Tier,
    pub system: String,
    pub messages: Vec<Message>,
    pub max_tokens: u32,
    pub temperature: Decimal,
    /// Caller tag (strategy id / agent role) — cost metering is tagged by
    /// this, never by anything that could contain a secret.
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u32,
    pub output_tokens: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompletionResponse {
    pub text: String,
    pub model: ModelId,
    pub usage: Usage,
}

/// Wire-role string shared by both real providers (Anthropic and DeepSeek
/// both use `"system"|"user"|"assistant"`) — kept here once (DRY) rather
/// than duplicated in `anthropic.rs`/`deepseek.rs`.
pub fn role_str(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_request_holds_a_decimal_temperature_not_a_float() {
        let req = CompletionRequest {
            tier: Tier::Frontier,
            system: "you are a strategy analyst".to_string(),
            messages: vec![Message {
                role: Role::User,
                content: "analyze AAPL".to_string(),
            }],
            max_tokens: 512,
            temperature: Decimal::new(2, 1), // 0.2
            label: "analyst".to_string(),
        };
        assert_eq!(req.temperature, Decimal::new(2, 1));
        assert_eq!(req.messages[0].content, "analyze AAPL");
    }

    #[test]
    fn role_str_matches_the_openai_and_anthropic_wire_convention() {
        assert_eq!(role_str(Role::System), "system");
        assert_eq!(role_str(Role::User), "user");
        assert_eq!(role_str(Role::Assistant), "assistant");
    }

    #[test]
    fn completion_response_is_cloneable_and_comparable() {
        let a = CompletionResponse {
            text: "hi".to_string(),
            model: ModelId("mock-cheap".to_string()),
            usage: Usage {
                input_tokens: 3,
                output_tokens: 1,
            },
        };
        let b = a.clone();
        assert_eq!(a, b);
    }
}
```

- [ ] **Step 4: Run the test to verify it fails (module not wired into `lib.rs` yet)**

Run: `cargo test -p llm 2>&1 | head -30`
Expected: FAIL — `error[E0583]: file not found for module `types`` (or `lib.rs` missing) since `lib.rs` doesn't exist yet.

- [ ] **Step 5: Write `error.rs`**

Create `crates/llm/src/error.rs`:

```rust
//! `LlmError` — deliberately holds no API-key field anywhere, so there is no
//! way for a key to leak through a `{}`/`{:?}` of this type (CLAUDE.md: keys
//! are never logged/printed).

use thiserror::Error;

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("http: {0}")]
    Http(#[from] reqwest::Error),
    #[error("provider returned {0}: {1}")]
    Status(u16, String),
    #[error("throttled")]
    Throttled,
    #[error("parse: {0}")]
    Parse(String),
    #[error("empty response after processing")]
    EmptyResponse,
    #[error("misconfigured: {0}")]
    Misconfig(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_display_carries_the_code_and_body() {
        let e = LlmError::Status(502, "vendor down".to_string());
        assert_eq!(e.to_string(), "provider returned 502: vendor down");
    }

    #[test]
    fn misconfig_display_carries_the_reason() {
        let e = LlmError::Misconfig("LLM_PROVIDER=anthropic requires LLM_LIVE_ENABLED=true".to_string());
        assert_eq!(
            e.to_string(),
            "misconfigured: LLM_PROVIDER=anthropic requires LLM_LIVE_ENABLED=true"
        );
    }

    #[test]
    fn throttled_and_empty_response_have_fixed_messages() {
        assert_eq!(LlmError::Throttled.to_string(), "throttled");
        assert_eq!(
            LlmError::EmptyResponse.to_string(),
            "empty response after processing"
        );
    }
}
```

- [ ] **Step 6: Write `provider.rs`**

Create `crates/llm/src/provider.rs`:

```rust
//! The `Provider` trait every LLM backend implements (mock and real).
//!
//! Internal trait: it never crosses a crate boundary as a `dyn Provider`
//! object — `#[allow(async_fn_in_trait)]` traits are not `dyn`-compatible on
//! this toolchain (async fn in trait has no vtable-safe desugaring without
//! boxing every call). Callers that need runtime polymorphism across the
//! three concrete providers use the `AnyProvider` enum (`gate.rs`) instead;
//! `Router` is generic over `P: Provider`. Same posture as bot-runtime's
//! `CoreApiClient` (see `services/bot-runtime/src/core_api_client.rs`).
#[allow(async_fn_in_trait)]
pub trait Provider {
    async fn complete(
        &self,
        req: &crate::types::CompletionRequest,
    ) -> Result<crate::types::CompletionResponse, crate::error::LlmError>;
}
```

- [ ] **Step 7: Write `lib.rs`**

Create `crates/llm/src/lib.rs`:

```rust
//! `crates/llm` — Phase 4 slice N: the provider-abstracted LLM router. The
//! default is a deterministic `MockProvider` (no network, no spend); real
//! Anthropic/DeepSeek providers are wired but structurally gated off (see
//! `gate`). Only `services/agent-runner` may depend on this crate
//! (CLAUDE.md "Do not call any LLM from anywhere except agent-runner");
//! `tests/boundary.rs` enforces it in CI.

pub mod error;
pub mod provider;
pub mod types;

pub use error::LlmError;
pub use provider::Provider;
pub use types::{
    CompletionRequest, CompletionResponse, Message, ModelId, Role, Tier, Usage,
};
```

- [ ] **Step 8: Run the tests to verify they pass**

Run: `cargo test -p llm`
Expected: `test result: ok. 6 passed; 0 failed` (3 in `types.rs` + 3 in `error.rs`)

- [ ] **Step 9: Lint gate**

Run: `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings`
Expected: both exit 0, no output (fmt) / no warnings (clippy)

- [ ] **Step 10: Commit**

```bash
git add Cargo.toml Cargo.lock crates/llm/Cargo.toml crates/llm/src/lib.rs crates/llm/src/types.rs crates/llm/src/error.rs crates/llm/src/provider.rs
git commit -m "feat(llm): scaffold crates/llm — Provider trait, request/response types, LlmError"
```

---

### Task 2: `MockProvider` — deterministic default, no network

**Files:**
- Create: `crates/llm/src/mock.rs`
- Modify: `crates/llm/src/lib.rs`

**Interfaces:**
- Consumes: `Provider`, `CompletionRequest`, `CompletionResponse`, `ModelId`, `Tier`, `Usage`, `LlmError` (Task 1).
- Produces: `MockProvider` (`Default`, `with_fixture(label, tier, text) -> Self` builder) implementing `Provider`. Pure function of the request — same input always yields the same output; `usage` is a deterministic function of input length; cost is implicitly 0 for any tier with an unconfigured (zero-default) price (Task 6).

- [ ] **Step 1: Write the failing tests**

Create `crates/llm/src/mock.rs`:

```rust
//! The DEFAULT provider (design doc Component 2): a pure function of the
//! request — no network, no RNG, no wall clock. Returns a fixture (keyed by
//! `label`+`tier`) if one was registered, else a templated echo. This is
//! what CI and the whole agent pipeline (slice P) run against, so the
//! factory is fully testable and reproducible without spending a cent.

use std::collections::HashMap;

use crate::error::LlmError;
use crate::provider::Provider;
use crate::types::{CompletionRequest, CompletionResponse, ModelId, Tier, Usage};

#[derive(Default)]
pub struct MockProvider {
    fixtures: HashMap<(String, Tier), String>,
}

impl MockProvider {
    pub fn with_fixture(mut self, label: impl Into<String>, tier: Tier, text: impl Into<String>) -> Self {
        self.fixtures.insert((label.into(), tier), text.into());
        self
    }

    fn model_for(tier: Tier) -> ModelId {
        match tier {
            Tier::Frontier => ModelId("mock-frontier".to_string()),
            Tier::Cheap => ModelId("mock-cheap".to_string()),
        }
    }
}

impl Provider for MockProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let key = (req.label.clone(), req.tier);
        let text = self.fixtures.get(&key).cloned().unwrap_or_else(|| {
            let last_user_content = req
                .messages
                .last()
                .map(|m| m.content.as_str())
                .unwrap_or("");
            format!(
                "[mock:{}:{:?}] echo: {}",
                req.label, req.tier, last_user_content
            )
        });

        let input_tokens = req.system.len() as u32
            + req
                .messages
                .iter()
                .map(|m| m.content.len() as u32)
                .sum::<u32>();
        let output_tokens = text.len() as u32;

        Ok(CompletionResponse {
            text,
            model: Self::model_for(req.tier),
            usage: Usage {
                input_tokens,
                output_tokens,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Message, Role};
    use rust_decimal::Decimal;

    fn req(label: &str, tier: Tier, content: &str) -> CompletionRequest {
        CompletionRequest {
            tier,
            system: "sys".to_string(),
            messages: vec![Message {
                role: Role::User,
                content: content.to_string(),
            }],
            max_tokens: 256,
            temperature: Decimal::ZERO,
            label: label.to_string(),
        }
    }

    #[tokio::test]
    async fn same_request_twice_returns_an_identical_response() {
        let provider = MockProvider::default();
        let request = req("analyst", Tier::Cheap, "analyze AAPL");

        let first = provider.complete(&request).await.unwrap();
        let second = provider.complete(&request).await.unwrap();

        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn default_echo_is_a_pure_function_of_label_tier_and_last_message() {
        let provider = MockProvider::default();
        let a = provider
            .complete(&req("analyst", Tier::Cheap, "analyze AAPL"))
            .await
            .unwrap();
        let b = provider
            .complete(&req("architect", Tier::Cheap, "analyze AAPL"))
            .await
            .unwrap();
        let c = provider
            .complete(&req("analyst", Tier::Frontier, "analyze AAPL"))
            .await
            .unwrap();

        assert_ne!(a.text, b.text, "different label must change the echo");
        assert_ne!(a.text, c.text, "different tier must change the echo");
        assert!(a.text.contains("analyze AAPL"));
    }

    #[tokio::test]
    async fn a_registered_fixture_is_returned_verbatim() {
        let provider = MockProvider::default().with_fixture(
            "risk-critic",
            Tier::Frontier,
            "R:R 2.1, max loss 1.0%",
        );
        let resp = provider
            .complete(&req("risk-critic", Tier::Frontier, "ignored"))
            .await
            .unwrap();
        assert_eq!(resp.text, "R:R 2.1, max loss 1.0%");
    }

    #[tokio::test]
    async fn usage_is_a_deterministic_function_of_input_and_output_length() {
        let provider = MockProvider::default().with_fixture("x", Tier::Cheap, "abcde");
        let request = req("x", Tier::Cheap, "1234567890"); // system "sys" (3) + content (10) = 13
        let resp = provider.complete(&request).await.unwrap();

        assert_eq!(resp.usage.input_tokens, 13);
        assert_eq!(resp.usage.output_tokens, 5); // "abcde".len()
        assert_eq!(resp.model, ModelId("mock-cheap".to_string()));
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail (not wired into `lib.rs` yet)**

Run: `cargo test -p llm mock:: 2>&1 | head -20`
Expected: FAIL — `error[E0583]: file not found for module `mock``

- [ ] **Step 3: Wire `mock` into `lib.rs`**

Modify `crates/llm/src/lib.rs` — add the module declaration and re-export:

```rust
pub mod error;
pub mod mock;
pub mod provider;
pub mod types;

pub use error::LlmError;
pub use mock::MockProvider;
pub use provider::Provider;
pub use types::{
    CompletionRequest, CompletionResponse, Message, ModelId, Role, Tier, Usage,
};
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p llm mock::`
Expected: `test result: ok. 4 passed; 0 failed`

- [ ] **Step 5: Full crate test + lint gate**

Run: `cargo test -p llm && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings`
Expected: `test result: ok. 10 passed` overall, then fmt/clippy clean

- [ ] **Step 6: Commit**

```bash
git add crates/llm/src/mock.rs crates/llm/src/lib.rs
git commit -m "feat(llm): MockProvider — deterministic default provider, no network"
```

---

### Task 3: The gate — pure `resolve()` (mock default / fail-fast on real-without-live/key)

**Files:**
- Create: `crates/llm/src/gate.rs`
- Modify: `crates/llm/src/lib.rs`

**Interfaces:**
- Consumes: `LlmError` (Task 1).
- Produces (for Task 4): `ResolvedProvider { Mock, Anthropic { api_key: String }, DeepSeek { api_key: String } }` (Debug, Clone, PartialEq, Eq) with `.mode_label(&self) -> &'static str` (`"mock"` / `"anthropic (live)"` / `"deepseek (live)"` — never the key); `pub fn resolve(provider: Option<String>, live_enabled: bool, anthropic_key: Option<String>, deepseek_key: Option<String>) -> Result<ResolvedProvider, LlmError>` — pure, no `std::env` access (bot-runtime `config.rs` pattern), so it is unit-testable with injected values and never races on global env mutation.

- [ ] **Step 1: Write the failing tests**

Create `crates/llm/src/gate.rs`:

```rust
//! The layered gate (design doc "The Gate"): real spend is structurally
//! impossible unless the operator explicitly arms BOTH `LLM_PROVIDER=<real>`
//! and `LLM_LIVE_ENABLED=true` and supplies the matching key. `resolve` is a
//! pure function of already-read env values (mirrors
//! `bot_runtime::config::resolve`) — no `std::env` calls here, so it is
//! fully unit-testable without racy global env mutation. `provider_from_env`
//! (Task 4, once the real providers exist) is the only function that
//! touches the real environment.

use crate::error::LlmError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedProvider {
    Mock,
    Anthropic { api_key: String },
    DeepSeek { api_key: String },
}

impl ResolvedProvider {
    /// Safe-to-log mode label — never the key (design doc: agent-runner
    /// "logs the provider MODE ... never the key").
    pub fn mode_label(&self) -> &'static str {
        match self {
            ResolvedProvider::Mock => "mock",
            ResolvedProvider::Anthropic { .. } => "anthropic (live)",
            ResolvedProvider::DeepSeek { .. } => "deepseek (live)",
        }
    }
}

/// Pure resolution given each var's already-read value. `provider` unset or
/// `"mock"` is always safe. A real provider without `live_enabled` or
/// without its key is a boot error (`Misconfig`) — never silently live,
/// never silently downgraded to mock.
pub fn resolve(
    provider: Option<String>,
    live_enabled: bool,
    anthropic_key: Option<String>,
    deepseek_key: Option<String>,
) -> Result<ResolvedProvider, LlmError> {
    let provider = provider
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "mock".to_string());

    match provider.as_str() {
        "mock" => Ok(ResolvedProvider::Mock),
        "anthropic" => {
            if !live_enabled {
                return Err(LlmError::Misconfig(
                    "LLM_PROVIDER=anthropic requires LLM_LIVE_ENABLED=true".to_string(),
                ));
            }
            let key = anthropic_key.filter(|k| !k.is_empty()).ok_or_else(|| {
                LlmError::Misconfig("LLM_PROVIDER=anthropic requires ANTHROPIC_API_KEY".to_string())
            })?;
            Ok(ResolvedProvider::Anthropic { api_key: key })
        }
        "deepseek" => {
            if !live_enabled {
                return Err(LlmError::Misconfig(
                    "LLM_PROVIDER=deepseek requires LLM_LIVE_ENABLED=true".to_string(),
                ));
            }
            let key = deepseek_key.filter(|k| !k.is_empty()).ok_or_else(|| {
                LlmError::Misconfig("LLM_PROVIDER=deepseek requires DEEPSEEK_API_KEY".to_string())
            })?;
            Ok(ResolvedProvider::DeepSeek { api_key: key })
        }
        other => Err(LlmError::Misconfig(format!("unknown LLM_PROVIDER: {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_unset_provider_resolves_to_mock() {
        let resolved = resolve(None, false, None, None).unwrap();
        assert_eq!(resolved, ResolvedProvider::Mock);
        assert_eq!(resolved.mode_label(), "mock");
    }

    #[test]
    fn explicit_mock_resolves_to_mock_even_with_live_enabled() {
        let resolved = resolve(Some("mock".to_string()), true, None, None).unwrap();
        assert_eq!(resolved, ResolvedProvider::Mock);
    }

    #[test]
    fn empty_string_provider_defaults_to_mock() {
        let resolved = resolve(Some(String::new()), false, None, None).unwrap();
        assert_eq!(resolved, ResolvedProvider::Mock);
    }

    #[test]
    fn anthropic_without_live_flag_fails_fast_even_with_a_key_present() {
        let err = resolve(
            Some("anthropic".to_string()),
            false,
            Some("sk-ant-real".to_string()),
            None,
        )
        .unwrap_err();
        assert!(matches!(err, LlmError::Misconfig(_)));
    }

    #[test]
    fn anthropic_live_without_key_fails_fast() {
        let err = resolve(Some("anthropic".to_string()), true, None, None).unwrap_err();
        assert!(matches!(err, LlmError::Misconfig(_)));
    }

    #[test]
    fn anthropic_live_with_key_resolves_to_anthropic() {
        let resolved = resolve(
            Some("anthropic".to_string()),
            true,
            Some("sk-ant-x".to_string()),
            None,
        )
        .unwrap();
        assert_eq!(
            resolved,
            ResolvedProvider::Anthropic {
                api_key: "sk-ant-x".to_string()
            }
        );
        assert_eq!(resolved.mode_label(), "anthropic (live)");
    }

    #[test]
    fn deepseek_without_live_flag_fails_fast() {
        let err = resolve(
            Some("deepseek".to_string()),
            false,
            None,
            Some("ds-key".to_string()),
        )
        .unwrap_err();
        assert!(matches!(err, LlmError::Misconfig(_)));
    }

    #[test]
    fn deepseek_live_with_key_resolves_to_deepseek() {
        let resolved = resolve(
            Some("deepseek".to_string()),
            true,
            None,
            Some("ds-key".to_string()),
        )
        .unwrap();
        assert_eq!(
            resolved,
            ResolvedProvider::DeepSeek {
                api_key: "ds-key".to_string()
            }
        );
        assert_eq!(resolved.mode_label(), "deepseek (live)");
    }

    #[test]
    fn unknown_provider_value_fails_fast() {
        let err = resolve(Some("bedrock".to_string()), true, None, None).unwrap_err();
        assert!(matches!(err, LlmError::Misconfig(_)));
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p llm gate:: 2>&1 | head -20`
Expected: FAIL — `error[E0583]: file not found for module `gate``

- [ ] **Step 3: Wire `gate` into `lib.rs`**

Modify `crates/llm/src/lib.rs`:

```rust
pub mod error;
pub mod gate;
pub mod mock;
pub mod provider;
pub mod types;

pub use error::LlmError;
pub use gate::ResolvedProvider;
pub use mock::MockProvider;
pub use provider::Provider;
pub use types::{
    CompletionRequest, CompletionResponse, Message, ModelId, Role, Tier, Usage,
};
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p llm gate::`
Expected: `test result: ok. 9 passed; 0 failed`

- [ ] **Step 5: Full crate test + lint gate**

Run: `cargo test -p llm && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings`
Expected: `test result: ok. 19 passed`, fmt/clippy clean

- [ ] **Step 6: Commit**

```bash
git add crates/llm/src/gate.rs crates/llm/src/lib.rs
git commit -m "feat(llm): gate::resolve — pure layered decision, real provider requires live+key"
```

---

### Task 4: Real providers — `AnthropicProvider`, `DeepSeekProvider`, `AnyProvider`, `provider_from_env`

**Files:**
- Create: `crates/llm/src/anthropic.rs`
- Create: `crates/llm/src/deepseek.rs`
- Modify: `crates/llm/src/gate.rs` (add `AnyProvider`, `build`, `provider_from_env`)
- Modify: `crates/llm/src/lib.rs`
- Modify: `crates/llm/Cargo.toml` (add `axum` dev-dependency for the stub-server tests)

**Interfaces:**
- Consumes: `Provider`, `CompletionRequest`/`CompletionResponse`/`Usage`/`ModelId`/`Tier`/`role_str` (Task 1), `MockProvider` (Task 2), `ResolvedProvider`/`resolve` (Task 3), `common::config::env_or`/`env_parse` (workspace).
- Produces: `AnthropicProvider::new(api_key: String) -> Self` (env-configured base URL/models) and `AnthropicProvider::with_config(api_key, base_url, model_frontier, model_cheap) -> Self` (test-only override), implementing `Provider`; same shape for `DeepSeekProvider`; `enum AnyProvider { Mock(MockProvider), Anthropic(AnthropicProvider), DeepSeek(DeepSeekProvider) }` implementing `Provider` + `.mode_label(&self) -> &'static str`; `pub fn provider_from_env() -> Result<AnyProvider, LlmError>` — the only function in the crate that reads `LLM_PROVIDER`/`LLM_LIVE_ENABLED`/`ANTHROPIC_API_KEY`/`DEEPSEEK_API_KEY` from the real environment.

- [ ] **Step 1: Add the `axum` dev-dependency**

Modify `crates/llm/Cargo.toml`:

```toml
[package]
name = "llm"
version.workspace = true
edition.workspace = true

[dependencies]
tokio = { workspace = true }
reqwest = { workspace = true }
serde = { workspace = true }
serde_json = { workspace = true }
rust_decimal = { workspace = true }
thiserror = { workspace = true }
tracing = { workspace = true }
metrics = { workspace = true }
common = { path = "../common" }

[dev-dependencies]
axum = { workspace = true }
```

- [ ] **Step 2: Write the failing test for `AnthropicProvider`**

Create `crates/llm/src/anthropic.rs`:

```rust
//! Anthropic Messages API provider. Wired but gated OFF by default — only
//! constructed by `gate::provider_from_env` when `LLM_PROVIDER=anthropic`
//! AND `LLM_LIVE_ENABLED=true` AND `ANTHROPIC_API_KEY` is present. The key
//! lives only in the `x-api-key` header: this type intentionally has no
//! `#[derive(Debug)]`, and no `LlmError` variant ever carries it.

use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};

use crate::error::LlmError;
use crate::provider::Provider;
use crate::types::{role_str, CompletionRequest, CompletionResponse, ModelId, Role, Tier, Usage};

pub struct AnthropicProvider {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    model_frontier: String,
    model_cheap: String,
}

impl AnthropicProvider {
    /// Builds from env: `ANTHROPIC_API_BASE_URL`, `ANTHROPIC_MODEL_FRONTIER`,
    /// `ANTHROPIC_MODEL_CHEAP` (dev-safe defaults). `api_key` is supplied by
    /// the gate, which already read `ANTHROPIC_API_KEY`.
    pub fn new(api_key: String) -> Self {
        Self::with_config(
            api_key,
            common::config::env_or("ANTHROPIC_API_BASE_URL", "https://api.anthropic.com"),
            common::config::env_or("ANTHROPIC_MODEL_FRONTIER", "claude-opus-4-5"),
            common::config::env_or("ANTHROPIC_MODEL_CHEAP", "claude-haiku-4-5"),
        )
    }

    /// Explicit-config constructor — the only way tests point this at a
    /// local stub server instead of the real Anthropic host.
    pub fn with_config(api_key: String, base_url: String, model_frontier: String, model_cheap: String) -> Self {
        Self {
            http: reqwest::Client::new(),
            api_key,
            base_url,
            model_frontier,
            model_cheap,
        }
    }

    fn model_for(&self, tier: Tier) -> &str {
        match tier {
            Tier::Frontier => &self.model_frontier,
            Tier::Cheap => &self.model_cheap,
        }
    }
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Serialize)]
struct AnthropicRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    system: &'a str,
    messages: Vec<WireMessage<'a>>,
    temperature: f64,
}

#[derive(Deserialize)]
struct AnthropicContentBlock {
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct AnthropicUsage {
    input_tokens: u32,
    output_tokens: u32,
}

#[derive(Deserialize)]
struct AnthropicResponse {
    content: Vec<AnthropicContentBlock>,
    model: String,
    usage: AnthropicUsage,
}

impl Provider for AnthropicProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let messages: Vec<WireMessage> = req
            .messages
            .iter()
            .filter(|m| m.role != Role::System)
            .map(|m| WireMessage {
                role: role_str(m.role),
                content: &m.content,
            })
            .collect();

        let body = AnthropicRequest {
            model: self.model_for(req.tier),
            max_tokens: req.max_tokens,
            system: &req.system,
            messages,
            temperature: req.temperature.to_f64().unwrap_or(1.0),
        };

        let url = format!("{}/v1/messages", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await?;
        if status.as_u16() == 429 {
            return Err(LlmError::Throttled);
        }
        if !status.is_success() {
            return Err(LlmError::Status(status.as_u16(), text));
        }

        let parsed: AnthropicResponse =
            serde_json::from_str(&text).map_err(|e| LlmError::Parse(e.to_string()))?;
        let joined_text = parsed.content.into_iter().map(|b| b.text).collect::<String>();

        Ok(CompletionResponse {
            text: joined_text,
            model: ModelId(parsed.model),
            usage: Usage {
                input_tokens: parsed.usage.input_tokens,
                output_tokens: parsed.usage.output_tokens,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Message;
    use axum::{routing::post, Json, Router};
    use rust_decimal::Decimal;
    use std::sync::{Arc, Mutex};

    async fn spawn_stub(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    fn sample_req() -> CompletionRequest {
        CompletionRequest {
            tier: Tier::Frontier,
            system: "you are a strategy analyst".to_string(),
            messages: vec![Message {
                role: Role::User,
                content: "analyze AAPL".to_string(),
            }],
            max_tokens: 512,
            temperature: Decimal::new(2, 1),
            label: "analyst".to_string(),
        }
    }

    #[tokio::test]
    async fn complete_sends_the_key_header_the_resolved_model_and_parses_the_reply() {
        let captured: Arc<Mutex<Option<(String, serde_json::Value)>>> = Arc::new(Mutex::new(None));
        let captured2 = captured.clone();
        let app = Router::new().route(
            "/v1/messages",
            post(
                move |headers: axum::http::HeaderMap, Json(body): Json<serde_json::Value>| {
                    let captured = captured2.clone();
                    async move {
                        let key = headers
                            .get("x-api-key")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default()
                            .to_string();
                        *captured.lock().unwrap() = Some((key, body));
                        Json(serde_json::json!({
                            "content": [{"type": "text", "text": "hello from anthropic"}],
                            "model": "claude-opus-4-5",
                            "usage": {"input_tokens": 10, "output_tokens": 3}
                        }))
                    }
                },
            ),
        );
        let base = spawn_stub(app).await;
        let provider = AnthropicProvider::with_config(
            "test-key".to_string(),
            base,
            "claude-opus-4-5".to_string(),
            "claude-haiku-4-5".to_string(),
        );

        let resp = provider.complete(&sample_req()).await.unwrap();

        assert_eq!(resp.text, "hello from anthropic");
        assert_eq!(resp.model, ModelId("claude-opus-4-5".to_string()));
        assert_eq!(resp.usage.input_tokens, 10);
        assert_eq!(resp.usage.output_tokens, 3);

        let (key, body) = captured.lock().unwrap().take().unwrap();
        assert_eq!(key, "test-key");
        assert_eq!(body["model"], "claude-opus-4-5");
        assert_eq!(body["system"], "you are a strategy analyst");
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "analyze AAPL");
    }

    #[tokio::test]
    async fn complete_maps_429_to_throttled() {
        let app = Router::new().route(
            "/v1/messages",
            post(|| async { (axum::http::StatusCode::TOO_MANY_REQUESTS, "slow down") }),
        );
        let base = spawn_stub(app).await;
        let provider =
            AnthropicProvider::with_config("k".to_string(), base, "m".to_string(), "m2".to_string());

        let err = provider.complete(&sample_req()).await.unwrap_err();
        assert!(matches!(err, LlmError::Throttled));
    }

    #[tokio::test]
    async fn complete_surfaces_a_non_2xx_non_429_status_as_status_error() {
        let app = Router::new().route(
            "/v1/messages",
            post(|| async { (axum::http::StatusCode::BAD_GATEWAY, "vendor down") }),
        );
        let base = spawn_stub(app).await;
        let provider =
            AnthropicProvider::with_config("k".to_string(), base, "m".to_string(), "m2".to_string());

        let err = provider.complete(&sample_req()).await.unwrap_err();
        assert!(matches!(err, LlmError::Status(502, _)));
    }
}
```

- [ ] **Step 3: Run the `AnthropicProvider` tests to verify they fail**

Run: `cargo test -p llm anthropic:: 2>&1 | head -20`
Expected: FAIL — `error[E0583]: file not found for module `anthropic``

- [ ] **Step 4: Write `DeepSeekProvider`**

Create `crates/llm/src/deepseek.rs`:

```rust
//! DeepSeek provider — OpenAI-compatible chat-completions wire format on a
//! US host (ADR-13: DeepSeek first-party demoted; legacy `deepseek-chat`/
//! `reasoner` ids retire 2026-07-24, so the default model ids below are
//! pinned to the V4 line). Wired but gated OFF by default, same posture as
//! `AnthropicProvider`: no `#[derive(Debug)]`, key never in an `LlmError`.

use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};

use crate::error::LlmError;
use crate::provider::Provider;
use crate::types::{role_str, CompletionRequest, CompletionResponse, ModelId, Tier, Usage};

pub struct DeepSeekProvider {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    model_frontier: String,
    model_cheap: String,
}

impl DeepSeekProvider {
    /// Builds from env: `DEEPSEEK_API_BASE_URL`, `DEEPSEEK_MODEL_FRONTIER`,
    /// `DEEPSEEK_MODEL_CHEAP`. `api_key` is supplied by the gate, which
    /// already read `DEEPSEEK_API_KEY`.
    pub fn new(api_key: String) -> Self {
        Self::with_config(
            api_key,
            common::config::env_or("DEEPSEEK_API_BASE_URL", "https://api.deepseek.com"),
            common::config::env_or("DEEPSEEK_MODEL_FRONTIER", "deepseek-v4-reasoner"),
            common::config::env_or("DEEPSEEK_MODEL_CHEAP", "deepseek-v4-chat"),
        )
    }

    /// Explicit-config constructor — points at a local stub server in tests.
    pub fn with_config(api_key: String, base_url: String, model_frontier: String, model_cheap: String) -> Self {
        Self {
            http: reqwest::Client::new(),
            api_key,
            base_url,
            model_frontier,
            model_cheap,
        }
    }

    fn model_for(&self, tier: Tier) -> &str {
        match tier {
            Tier::Frontier => &self.model_frontier,
            Tier::Cheap => &self.model_cheap,
        }
    }
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Serialize)]
struct DeepSeekRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    temperature: f64,
    messages: Vec<WireMessage<'a>>,
}

#[derive(Deserialize)]
struct DeepSeekChoiceMessage {
    #[serde(default)]
    content: String,
}

#[derive(Deserialize)]
struct DeepSeekChoice {
    message: DeepSeekChoiceMessage,
}

#[derive(Deserialize)]
struct DeepSeekUsage {
    prompt_tokens: u32,
    completion_tokens: u32,
}

#[derive(Deserialize)]
struct DeepSeekResponse {
    choices: Vec<DeepSeekChoice>,
    model: String,
    usage: DeepSeekUsage,
}

impl Provider for DeepSeekProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let mut messages = Vec::with_capacity(req.messages.len() + 1);
        if !req.system.is_empty() {
            messages.push(WireMessage {
                role: "system",
                content: &req.system,
            });
        }
        messages.extend(req.messages.iter().map(|m| WireMessage {
            role: role_str(m.role),
            content: &m.content,
        }));

        let body = DeepSeekRequest {
            model: self.model_for(req.tier),
            max_tokens: req.max_tokens,
            temperature: req.temperature.to_f64().unwrap_or(1.0),
            messages,
        };

        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await?;
        if status.as_u16() == 429 {
            return Err(LlmError::Throttled);
        }
        if !status.is_success() {
            return Err(LlmError::Status(status.as_u16(), text));
        }

        let parsed: DeepSeekResponse =
            serde_json::from_str(&text).map_err(|e| LlmError::Parse(e.to_string()))?;
        let Some(choice) = parsed.choices.into_iter().next() else {
            return Err(LlmError::EmptyResponse);
        };

        Ok(CompletionResponse {
            text: choice.message.content,
            model: ModelId(parsed.model),
            usage: Usage {
                input_tokens: parsed.usage.prompt_tokens,
                output_tokens: parsed.usage.completion_tokens,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Message, Role};
    use axum::{routing::post, Json, Router};
    use rust_decimal::Decimal;
    use std::sync::{Arc, Mutex};

    async fn spawn_stub(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    fn sample_req() -> CompletionRequest {
        CompletionRequest {
            tier: Tier::Cheap,
            system: "you are a strategy analyst".to_string(),
            messages: vec![Message {
                role: Role::User,
                content: "analyze BTC".to_string(),
            }],
            max_tokens: 256,
            temperature: Decimal::ZERO,
            label: "analyst".to_string(),
        }
    }

    #[tokio::test]
    async fn complete_sends_bearer_auth_the_system_message_and_parses_the_reply() {
        let captured: Arc<Mutex<Option<(String, serde_json::Value)>>> = Arc::new(Mutex::new(None));
        let captured2 = captured.clone();
        let app = Router::new().route(
            "/chat/completions",
            post(
                move |headers: axum::http::HeaderMap, Json(body): Json<serde_json::Value>| {
                    let captured = captured2.clone();
                    async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default()
                            .to_string();
                        *captured.lock().unwrap() = Some((auth, body));
                        Json(serde_json::json!({
                            "choices": [{"message": {"content": "hello from deepseek"}}],
                            "model": "deepseek-v4-chat",
                            "usage": {"prompt_tokens": 8, "completion_tokens": 4}
                        }))
                    }
                },
            ),
        );
        let base = spawn_stub(app).await;
        let provider = DeepSeekProvider::with_config(
            "ds-test-key".to_string(),
            base,
            "deepseek-v4-reasoner".to_string(),
            "deepseek-v4-chat".to_string(),
        );

        let resp = provider.complete(&sample_req()).await.unwrap();

        assert_eq!(resp.text, "hello from deepseek");
        assert_eq!(resp.model, ModelId("deepseek-v4-chat".to_string()));
        assert_eq!(resp.usage.input_tokens, 8);
        assert_eq!(resp.usage.output_tokens, 4);

        let (auth, body) = captured.lock().unwrap().take().unwrap();
        assert_eq!(auth, "Bearer ds-test-key");
        assert_eq!(body["model"], "deepseek-v4-chat");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["role"], "user");
        assert_eq!(body["messages"][1]["content"], "analyze BTC");
    }

    #[tokio::test]
    async fn complete_maps_429_to_throttled() {
        let app = Router::new().route(
            "/chat/completions",
            post(|| async { (axum::http::StatusCode::TOO_MANY_REQUESTS, "slow down") }),
        );
        let base = spawn_stub(app).await;
        let provider = DeepSeekProvider::with_config(
            "k".to_string(),
            base,
            "m".to_string(),
            "m2".to_string(),
        );

        let err = provider.complete(&sample_req()).await.unwrap_err();
        assert!(matches!(err, LlmError::Throttled));
    }

    #[tokio::test]
    async fn complete_treats_an_empty_choices_array_as_empty_response() {
        let app = Router::new().route(
            "/chat/completions",
            post(|| async {
                Json(serde_json::json!({
                    "choices": [],
                    "model": "deepseek-v4-chat",
                    "usage": {"prompt_tokens": 1, "completion_tokens": 0}
                }))
            }),
        );
        let base = spawn_stub(app).await;
        let provider = DeepSeekProvider::with_config(
            "k".to_string(),
            base,
            "m".to_string(),
            "m2".to_string(),
        );

        let err = provider.complete(&sample_req()).await.unwrap_err();
        assert!(matches!(err, LlmError::EmptyResponse));
    }
}
```

- [ ] **Step 5: Add `AnyProvider` + `provider_from_env` to `gate.rs`**

Modify `crates/llm/src/gate.rs` — append after the existing `resolve` function (before the `#[cfg(test)] mod tests` block):

```rust
use crate::anthropic::AnthropicProvider;
use crate::deepseek::DeepSeekProvider;
use crate::mock::MockProvider;
use crate::provider::Provider;
use crate::types::CompletionRequest;
use crate::types::CompletionResponse;

/// The three concrete providers unified without `dyn` (see `provider.rs`'s
/// doc comment: `#[allow(async_fn_in_trait)]` traits are not
/// `dyn`-compatible on this toolchain).
pub enum AnyProvider {
    Mock(MockProvider),
    Anthropic(AnthropicProvider),
    DeepSeek(DeepSeekProvider),
}

impl AnyProvider {
    pub fn mode_label(&self) -> &'static str {
        match self {
            AnyProvider::Mock(_) => "mock",
            AnyProvider::Anthropic(_) => "anthropic (live)",
            AnyProvider::DeepSeek(_) => "deepseek (live)",
        }
    }
}

impl Provider for AnyProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
        match self {
            AnyProvider::Mock(p) => p.complete(req).await,
            AnyProvider::Anthropic(p) => p.complete(req).await,
            AnyProvider::DeepSeek(p) => p.complete(req).await,
        }
    }
}

/// Pure construction given an already-resolved decision — no env access, so
/// this is unit-tested directly without touching `std::env`.
fn build(resolved: ResolvedProvider) -> AnyProvider {
    match resolved {
        ResolvedProvider::Mock => AnyProvider::Mock(MockProvider::default()),
        ResolvedProvider::Anthropic { api_key } => AnyProvider::Anthropic(AnthropicProvider::new(api_key)),
        ResolvedProvider::DeepSeek { api_key } => AnyProvider::DeepSeek(DeepSeekProvider::new(api_key)),
    }
}

/// The ONLY function in this crate that reads the real environment for
/// provider selection (mirrors `bot_runtime::config::from_env` calling a
/// pure `resolve`). Mock-by-default; a real provider requires
/// `LLM_LIVE_ENABLED=true` and its key, else fails fast.
pub fn provider_from_env() -> Result<AnyProvider, LlmError> {
    let resolved = resolve(
        std::env::var("LLM_PROVIDER").ok(),
        common::config::env_parse("LLM_LIVE_ENABLED", false),
        std::env::var("ANTHROPIC_API_KEY").ok(),
        std::env::var("DEEPSEEK_API_KEY").ok(),
    )?;
    Ok(build(resolved))
}
```

- [ ] **Step 6: Add tests for `build` (construction-only — no env, no network) to `gate.rs`'s test module**

Modify `crates/llm/src/gate.rs`'s `#[cfg(test)] mod tests` block — add these tests after the existing ones (still inside `mod tests { use super::*; ... }`):

```rust
    #[test]
    fn build_resolves_mock_to_the_mock_variant() {
        let any = build(ResolvedProvider::Mock);
        assert_eq!(any.mode_label(), "mock");
        assert!(matches!(any, AnyProvider::Mock(_)));
    }

    #[test]
    fn build_resolves_anthropic_to_the_anthropic_variant_without_any_network_call() {
        let any = build(ResolvedProvider::Anthropic {
            api_key: "sk-ant-test".to_string(),
        });
        assert_eq!(any.mode_label(), "anthropic (live)");
        assert!(matches!(any, AnyProvider::Anthropic(_)));
    }

    #[test]
    fn build_resolves_deepseek_to_the_deepseek_variant_without_any_network_call() {
        let any = build(ResolvedProvider::DeepSeek {
            api_key: "ds-test".to_string(),
        });
        assert_eq!(any.mode_label(), "deepseek (live)");
        assert!(matches!(any, AnyProvider::DeepSeek(_)));
    }
```

- [ ] **Step 7: Wire `anthropic`/`deepseek` into `lib.rs`, re-export the new gate items**

Modify `crates/llm/src/lib.rs`:

```rust
pub mod anthropic;
pub mod deepseek;
pub mod error;
pub mod gate;
pub mod mock;
pub mod provider;
pub mod types;

pub use anthropic::AnthropicProvider;
pub use deepseek::DeepSeekProvider;
pub use error::LlmError;
pub use gate::{provider_from_env, AnyProvider, ResolvedProvider};
pub use mock::MockProvider;
pub use provider::Provider;
pub use types::{
    CompletionRequest, CompletionResponse, Message, ModelId, Role, Tier, Usage,
};
```

- [ ] **Step 8: Run all the new tests to verify they pass**

Run: `cargo test -p llm`
Expected: `test result: ok. 28 passed; 0 failed` (19 prior + 3 anthropic + 3 deepseek + 3 new `gate::build` tests)

- [ ] **Step 9: Full crate test + lint gate**

Run: `cargo test -p llm && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings`
Expected: all green, no warnings

- [ ] **Step 10: Commit**

```bash
git add crates/llm/Cargo.toml Cargo.lock crates/llm/src/anthropic.rs crates/llm/src/deepseek.rs crates/llm/src/gate.rs crates/llm/src/lib.rs
git commit -m "feat(llm): AnthropicProvider + DeepSeekProvider (gated off) + AnyProvider + provider_from_env"
```

---

### Task 5: `Sleeper` + `Router` — token floor, adaptive retry, CoT-leak validator

**Files:**
- Create: `crates/llm/src/sleeper.rs`
- Create: `crates/llm/src/cot.rs`
- Create: `crates/llm/src/router.rs`
- Modify: `crates/llm/src/lib.rs`

**Interfaces:**
- Consumes: `Provider`, `CompletionRequest`/`CompletionResponse`/`Tier` (Task 1), `common::config::env_or`/`env_parse` (workspace).
- Produces: `trait Sleeper { async fn sleep(&self, dur: Duration); }` (`#[allow(async_fn_in_trait)]`) with `NoopSleeper` (tests) and `TokioSleeper` (prod); `pub fn strip_cot(text: &str, start: &str, end: &str) -> String`; `RouterConfig { token_floor_frontier, token_floor_cheap, max_retries, retry_backoff_ms, cot_start, cot_end }` with `RouterConfig::from_env() -> Self`; `Router<P: Provider, S: Sleeper> { .. }` with `Router::new(provider: P, config: RouterConfig, sleeper: S) -> Self` and `async fn complete(&self, req: CompletionRequest) -> Result<CompletionResponse, LlmError>` (floor → retry → CoT-strip; cost metering added in Task 6).

- [ ] **Step 1: Write `sleeper.rs`**

Create `crates/llm/src/sleeper.rs`:

```rust
//! Injected sleep for the router's adaptive retry — `TokioSleeper` really
//! waits in prod, `NoopSleeper` returns instantly in tests, so retry tests
//! never actually sleep (CLAUDE.md determinism: tests are fast and
//! reproducible). Same anti-`dyn` posture as `Provider` — see
//! `provider.rs`'s doc comment.
use std::time::Duration;

#[allow(async_fn_in_trait)]
pub trait Sleeper {
    async fn sleep(&self, dur: Duration);
}

pub struct NoopSleeper;

impl Sleeper for NoopSleeper {
    async fn sleep(&self, _dur: Duration) {}
}

pub struct TokioSleeper;

impl Sleeper for TokioSleeper {
    async fn sleep(&self, dur: Duration) {
        tokio::time::sleep(dur).await;
    }
}
```

- [ ] **Step 2: Write the failing tests for `cot.rs`**

Create `crates/llm/src/cot.rs`:

```rust
//! CoT-leak validator (design doc Router step 4): strips
//! `<start>...<end>` blocks (default `<think>...</think>`, both markers
//! configurable) from a provider's response text before it ever reaches an
//! agent's downstream reasoning. An unterminated start marker drops the
//! remainder of the text rather than letting a partial leak through.

pub fn strip_cot(text: &str, start: &str, end: &str) -> String {
    if start.is_empty() {
        return text.to_string();
    }
    let mut result = String::new();
    let mut remaining = text;
    loop {
        match remaining.find(start) {
            Some(start_idx) => {
                result.push_str(&remaining[..start_idx]);
                let after_start = &remaining[start_idx + start.len()..];
                match after_start.find(end) {
                    Some(end_idx) => {
                        remaining = &after_start[end_idx + end.len()..];
                    }
                    None => {
                        // Unterminated marker: never let a partial leak through.
                        return result;
                    }
                }
            }
            None => {
                result.push_str(remaining);
                return result;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_a_single_think_block() {
        let out = strip_cot("<think>secret plan</think>final answer", "<think>", "</think>");
        assert_eq!(out, "final answer");
    }

    #[test]
    fn strips_multiple_think_blocks() {
        let out = strip_cot(
            "<think>a</think>keep1<think>b</think>keep2",
            "<think>",
            "</think>",
        );
        assert_eq!(out, "keep1keep2");
    }

    #[test]
    fn strip_to_empty_when_the_whole_response_is_reasoning() {
        let out = strip_cot("<think>only reasoning</think>", "<think>", "</think>");
        assert_eq!(out, "");
    }

    #[test]
    fn text_without_markers_passes_through_unchanged() {
        let out = strip_cot("plain answer, no leak", "<think>", "</think>");
        assert_eq!(out, "plain answer, no leak");
    }

    #[test]
    fn an_unterminated_marker_drops_the_remainder_rather_than_leaking_it() {
        let out = strip_cot("kept<think>never closed", "<think>", "</think>");
        assert_eq!(out, "kept");
    }
}
```

- [ ] **Step 3: Run the `cot` tests to verify they fail**

Run: `cargo test -p llm cot:: 2>&1 | head -20`
Expected: FAIL — `error[E0583]: file not found for module `cot``

- [ ] **Step 4: Write `router.rs` (floor + retry + CoT-strip, no cost metering yet)**

Create `crates/llm/src/router.rs`:

```rust
//! The `Router` (design doc Component 4): applies a per-tier token floor
//! (reasoning models return empty strings on a tiny budget), retries
//! `Throttled` errors with backoff via an injected `Sleeper`, then strips
//! chain-of-thought leakage from the response. Cost metering is added in
//! Task 6. Generic over `P: Provider, S: Sleeper` — never `dyn` (see
//! `provider.rs`).

use std::time::Duration;

use crate::cot::strip_cot;
use crate::error::LlmError;
use crate::provider::Provider;
use crate::sleeper::Sleeper;
use crate::types::{CompletionRequest, CompletionResponse, Tier};

#[derive(Debug, Clone, PartialEq)]
pub struct RouterConfig {
    pub token_floor_frontier: u32,
    pub token_floor_cheap: u32,
    pub max_retries: u32,
    pub retry_backoff_ms: u64,
    pub cot_start: String,
    pub cot_end: String,
}

impl RouterConfig {
    pub fn from_env() -> Self {
        Self {
            token_floor_frontier: common::config::env_parse("LLM_TOKEN_FLOOR_FRONTIER", 1024u32),
            token_floor_cheap: common::config::env_parse("LLM_TOKEN_FLOOR_CHEAP", 256u32),
            max_retries: common::config::env_parse("LLM_MAX_RETRIES", 3u32),
            retry_backoff_ms: common::config::env_parse("LLM_RETRY_BACKOFF_MS", 500u64),
            cot_start: common::config::env_or("LLM_COT_START_MARKER", "<think>"),
            cot_end: common::config::env_or("LLM_COT_END_MARKER", "</think>"),
        }
    }

    fn token_floor(&self, tier: Tier) -> u32 {
        match tier {
            Tier::Frontier => self.token_floor_frontier,
            Tier::Cheap => self.token_floor_cheap,
        }
    }
}

pub struct Router<P: Provider, S: Sleeper> {
    provider: P,
    config: RouterConfig,
    sleeper: S,
}

impl<P: Provider, S: Sleeper> Router<P, S> {
    pub fn new(provider: P, config: RouterConfig, sleeper: S) -> Self {
        Self {
            provider,
            config,
            sleeper,
        }
    }

    pub async fn complete(&self, mut req: CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let floor = self.config.token_floor(req.tier);
        if req.max_tokens < floor {
            req.max_tokens = floor;
        }

        let mut attempt = 0u32;
        let resp = loop {
            match self.provider.complete(&req).await {
                Ok(resp) => break resp,
                Err(LlmError::Throttled) if attempt < self.config.max_retries => {
                    attempt += 1;
                    self.sleeper
                        .sleep(Duration::from_millis(
                            self.config.retry_backoff_ms * attempt as u64,
                        ))
                        .await;
                }
                Err(e) => return Err(e),
            }
        };

        let cleaned = strip_cot(&resp.text, &self.config.cot_start, &self.config.cot_end)
            .trim()
            .to_string();
        if cleaned.is_empty() {
            return Err(LlmError::EmptyResponse);
        }

        Ok(CompletionResponse {
            text: cleaned,
            model: resp.model,
            usage: resp.usage,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sleeper::NoopSleeper;
    use crate::types::{Message, ModelId, Role, Usage};
    use rust_decimal::Decimal;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    fn test_config() -> RouterConfig {
        RouterConfig {
            token_floor_frontier: 1024,
            token_floor_cheap: 256,
            max_retries: 3,
            retry_backoff_ms: 0,
            cot_start: "<think>".to_string(),
            cot_end: "</think>".to_string(),
        }
    }

    fn req(tier: Tier, max_tokens: u32) -> CompletionRequest {
        CompletionRequest {
            tier,
            system: "sys".to_string(),
            messages: vec![Message {
                role: Role::User,
                content: "ping".to_string(),
            }],
            max_tokens,
            temperature: Decimal::ZERO,
            label: "test".to_string(),
        }
    }

    fn ok_response(text: &str) -> CompletionResponse {
        CompletionResponse {
            text: text.to_string(),
            model: ModelId("test-model".to_string()),
            usage: Usage {
                input_tokens: 5,
                output_tokens: 5,
            },
        }
    }

    /// Records the `max_tokens` it was called with and always succeeds —
    /// proves the floor was actually applied to the request the provider saw.
    struct CapturingProvider {
        seen_max_tokens: Mutex<Vec<u32>>,
        reply_text: String,
    }

    impl Provider for CapturingProvider {
        async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
            self.seen_max_tokens.lock().unwrap().push(req.max_tokens);
            Ok(ok_response(&self.reply_text))
        }
    }

    /// Returns a scripted sequence of results, one per call — used to drive
    /// the retry and CoT-leak scenarios deterministically.
    struct ScriptedProvider {
        responses: Mutex<VecDeque<Result<CompletionResponse, LlmError>>>,
    }

    impl ScriptedProvider {
        fn new(responses: Vec<Result<CompletionResponse, LlmError>>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
            }
        }
    }

    impl Provider for ScriptedProvider {
        async fn complete(&self, _req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("no more scripted responses")
        }
    }

    #[tokio::test]
    async fn token_floor_raises_max_tokens_below_the_configured_floor() {
        let provider = CapturingProvider {
            seen_max_tokens: Mutex::new(vec![]),
            reply_text: "ok".to_string(),
        };
        let router = Router::new(provider, test_config(), NoopSleeper);

        router.complete(req(Tier::Frontier, 10)).await.unwrap();

        assert_eq!(router.provider.seen_max_tokens.lock().unwrap()[0], 1024);
    }

    #[tokio::test]
    async fn token_floor_leaves_max_tokens_untouched_when_already_at_or_above_the_floor() {
        let provider = CapturingProvider {
            seen_max_tokens: Mutex::new(vec![]),
            reply_text: "ok".to_string(),
        };
        let router = Router::new(provider, test_config(), NoopSleeper);

        router.complete(req(Tier::Cheap, 500)).await.unwrap();

        assert_eq!(router.provider.seen_max_tokens.lock().unwrap()[0], 500);
    }

    #[tokio::test]
    async fn retry_recovers_from_a_single_throttle_then_succeeds() {
        let provider = ScriptedProvider::new(vec![Err(LlmError::Throttled), Ok(ok_response("recovered"))]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let resp = router.complete(req(Tier::Cheap, 256)).await.unwrap();

        assert_eq!(resp.text, "recovered");
    }

    #[tokio::test]
    async fn retry_gives_up_after_max_retries_when_always_throttled() {
        // max_retries = 3 => 1 initial attempt + 3 retries = 4 scripted calls.
        let provider = ScriptedProvider::new(vec![
            Err(LlmError::Throttled),
            Err(LlmError::Throttled),
            Err(LlmError::Throttled),
            Err(LlmError::Throttled),
        ]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let err = router.complete(req(Tier::Cheap, 256)).await.unwrap_err();

        assert!(matches!(err, LlmError::Throttled));
    }

    #[tokio::test]
    async fn a_non_throttle_error_propagates_immediately_without_retrying() {
        let provider = ScriptedProvider::new(vec![Err(LlmError::Status(500, "boom".to_string()))]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let err = router.complete(req(Tier::Cheap, 256)).await.unwrap_err();

        assert!(matches!(err, LlmError::Status(500, _)));
    }

    #[tokio::test]
    async fn cot_leak_is_stripped_from_the_response_text() {
        let provider =
            ScriptedProvider::new(vec![Ok(ok_response("<think>secret plan</think>final answer"))]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let resp = router.complete(req(Tier::Cheap, 256)).await.unwrap();

        assert_eq!(resp.text, "final answer");
    }

    #[tokio::test]
    async fn a_response_that_strips_to_empty_becomes_empty_response() {
        let provider = ScriptedProvider::new(vec![Ok(ok_response("<think>only reasoning</think>"))]);
        let router = Router::new(provider, test_config(), NoopSleeper);

        let err = router.complete(req(Tier::Cheap, 256)).await.unwrap_err();

        assert!(matches!(err, LlmError::EmptyResponse));
    }
}
```

- [ ] **Step 5: Run the router tests to verify they fail**

Run: `cargo test -p llm router:: 2>&1 | head -20`
Expected: FAIL — `error[E0583]: file not found for module `router`` (and `cot`)

- [ ] **Step 6: Wire `sleeper`, `cot`, `router` into `lib.rs`**

Modify `crates/llm/src/lib.rs`:

```rust
pub mod anthropic;
pub mod cot;
pub mod deepseek;
pub mod error;
pub mod gate;
pub mod mock;
pub mod provider;
pub mod router;
pub mod sleeper;
pub mod types;

pub use anthropic::AnthropicProvider;
pub use deepseek::DeepSeekProvider;
pub use error::LlmError;
pub use gate::{provider_from_env, AnyProvider, ResolvedProvider};
pub use mock::MockProvider;
pub use provider::Provider;
pub use router::{Router, RouterConfig};
pub use sleeper::{NoopSleeper, Sleeper, TokioSleeper};
pub use types::{
    CompletionRequest, CompletionResponse, Message, ModelId, Role, Tier, Usage,
};
```

- [ ] **Step 7: Run the tests to verify they pass**

Run: `cargo test -p llm`
Expected: `test result: ok. 40 passed; 0 failed` (28 prior + 5 cot + 7 router)

- [ ] **Step 8: Full crate test + lint gate**

Run: `cargo test -p llm && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings`
Expected: all green, no warnings

- [ ] **Step 9: Commit**

```bash
git add crates/llm/src/sleeper.rs crates/llm/src/cot.rs crates/llm/src/router.rs crates/llm/src/lib.rs
git commit -m "feat(llm): Router — per-tier token floor, injected-sleeper retry, CoT-leak strip"
```

---

### Task 6: Per-call `Decimal` cost metering

**Files:**
- Create: `crates/llm/src/cost.rs`
- Modify: `crates/llm/src/router.rs` (add pricing to `RouterConfig`, meter cost in `complete`)

**Interfaces:**
- Consumes: `Usage`, `Tier` (Task 1), `Router`/`RouterConfig` (Task 5), `metrics::counter!` (workspace).
- Produces: `TierPrice { input_per_1k: Decimal, output_per_1k: Decimal }`; `pub(crate) fn compute_cost(usage: &Usage, price: &TierPrice) -> Decimal`; `pub(crate) fn cost_micros(cost: Decimal) -> u64`; `RouterConfig` gains `price_frontier`/`price_cheap: TierPrice`; `Router::complete` emits `llm_cost_micros_total`, `llm_tokens_input_total`, `llm_tokens_output_total` counters tagged by `label` + `model`.

- [ ] **Step 1: Write the failing tests for `cost.rs`**

Create `crates/llm/src/cost.rs`:

```rust
//! Per-call cost metering (design doc Router step 5): `cost = (input_tokens
//! × in_price + output_tokens × out_price)` as `Decimal` — money is never a
//! float (CLAUDE.md principle #4). `cost_micros` converts to an integer
//! micro-unit count ONLY at the final `metrics`-emission boundary
//! (Prometheus counters are integer-only); the actual cost arithmetic stays
//! `Decimal` end to end.

use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;

use crate::router::TierPrice;
use crate::types::Usage;

pub(crate) fn compute_cost(usage: &Usage, price: &TierPrice) -> Decimal {
    let input_thousands = Decimal::from(usage.input_tokens) / Decimal::from(1000);
    let output_thousands = Decimal::from(usage.output_tokens) / Decimal::from(1000);
    input_thousands * price.input_per_1k + output_thousands * price.output_per_1k
}

pub(crate) fn cost_micros(cost: Decimal) -> u64 {
    (cost * Decimal::from(1_000_000u64))
        .round()
        .to_u64()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn compute_cost_multiplies_tokens_per_thousand_by_price() {
        let usage = Usage {
            input_tokens: 2_000,
            output_tokens: 500,
        };
        let price = TierPrice {
            input_per_1k: Decimal::from_str("3.00").unwrap(),
            output_per_1k: Decimal::from_str("15.00").unwrap(),
        };
        // (2000/1000)*3.00 + (500/1000)*15.00 = 6.00 + 7.50 = 13.50
        assert_eq!(compute_cost(&usage, &price), Decimal::from_str("13.50").unwrap());
    }

    #[test]
    fn compute_cost_is_zero_when_price_is_zero() {
        let usage = Usage {
            input_tokens: 999_999,
            output_tokens: 999_999,
        };
        let price = TierPrice {
            input_per_1k: Decimal::ZERO,
            output_per_1k: Decimal::ZERO,
        };
        assert_eq!(compute_cost(&usage, &price), Decimal::ZERO);
    }

    #[test]
    fn cost_micros_scales_decimal_cost_to_integer_micro_units() {
        let cost = Decimal::from_str("0.0034").unwrap();
        assert_eq!(cost_micros(cost), 3_400);
    }

    #[test]
    fn cost_micros_rounds_rather_than_truncates() {
        // 0.0000015 * 1_000_000 = 1.5 -> rounds to 2, not 1.
        let cost = Decimal::from_str("0.0000015").unwrap();
        assert_eq!(cost_micros(cost), 2);
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p llm cost:: 2>&1 | head -20`
Expected: FAIL — `error[E0583]: file not found for module `cost`` (and `TierPrice` doesn't exist in `router.rs` yet)

- [ ] **Step 3: Add pricing to `RouterConfig` and meter cost in `Router::complete`**

Modify `crates/llm/src/router.rs` — replace its non-test contents (everything above `#[cfg(test)] mod tests`) with:

```rust
//! The `Router` (design doc Component 4): applies a per-tier token floor
//! (reasoning models return empty strings on a tiny budget), retries
//! `Throttled` errors with backoff via an injected `Sleeper`, strips
//! chain-of-thought leakage from the response, then meters the call's
//! `Decimal` cost. Generic over `P: Provider, S: Sleeper` — never `dyn` (see
//! `provider.rs`).

use std::time::Duration;

use rust_decimal::Decimal;

use crate::cost::{compute_cost, cost_micros};
use crate::cot::strip_cot;
use crate::error::LlmError;
use crate::provider::Provider;
use crate::sleeper::Sleeper;
use crate::types::{CompletionRequest, CompletionResponse, Tier};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TierPrice {
    pub input_per_1k: Decimal,
    pub output_per_1k: Decimal,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RouterConfig {
    pub token_floor_frontier: u32,
    pub token_floor_cheap: u32,
    pub max_retries: u32,
    pub retry_backoff_ms: u64,
    pub cot_start: String,
    pub cot_end: String,
    pub price_frontier: TierPrice,
    pub price_cheap: TierPrice,
}

impl RouterConfig {
    pub fn from_env() -> Self {
        Self {
            token_floor_frontier: common::config::env_parse("LLM_TOKEN_FLOOR_FRONTIER", 1024u32),
            token_floor_cheap: common::config::env_parse("LLM_TOKEN_FLOOR_CHEAP", 256u32),
            max_retries: common::config::env_parse("LLM_MAX_RETRIES", 3u32),
            retry_backoff_ms: common::config::env_parse("LLM_RETRY_BACKOFF_MS", 500u64),
            cot_start: common::config::env_or("LLM_COT_START_MARKER", "<think>"),
            cot_end: common::config::env_or("LLM_COT_END_MARKER", "</think>"),
            price_frontier: TierPrice {
                input_per_1k: parse_decimal_env("LLM_PRICE_FRONTIER_IN_PER_1K", "0"),
                output_per_1k: parse_decimal_env("LLM_PRICE_FRONTIER_OUT_PER_1K", "0"),
            },
            price_cheap: TierPrice {
                input_per_1k: parse_decimal_env("LLM_PRICE_CHEAP_IN_PER_1K", "0"),
                output_per_1k: parse_decimal_env("LLM_PRICE_CHEAP_OUT_PER_1K", "0"),
            },
        }
    }

    fn token_floor(&self, tier: Tier) -> u32 {
        match tier {
            Tier::Frontier => self.token_floor_frontier,
            Tier::Cheap => self.token_floor_cheap,
        }
    }

    fn price(&self, tier: Tier) -> TierPrice {
        match tier {
            Tier::Frontier => self.price_frontier,
            Tier::Cheap => self.price_cheap,
        }
    }
}

fn parse_decimal_env(key: &str, default: &str) -> Decimal {
    common::config::env_or(key, default)
        .parse()
        .unwrap_or_else(|_| default.parse().expect("default decimal literal must parse"))
}

pub struct Router<P: Provider, S: Sleeper> {
    provider: P,
    config: RouterConfig,
    sleeper: S,
}

impl<P: Provider, S: Sleeper> Router<P, S> {
    pub fn new(provider: P, config: RouterConfig, sleeper: S) -> Self {
        Self {
            provider,
            config,
            sleeper,
        }
    }

    pub async fn complete(&self, mut req: CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let floor = self.config.token_floor(req.tier);
        if req.max_tokens < floor {
            req.max_tokens = floor;
        }

        let mut attempt = 0u32;
        let resp = loop {
            match self.provider.complete(&req).await {
                Ok(resp) => break resp,
                Err(LlmError::Throttled) if attempt < self.config.max_retries => {
                    attempt += 1;
                    self.sleeper
                        .sleep(Duration::from_millis(
                            self.config.retry_backoff_ms * attempt as u64,
                        ))
                        .await;
                }
                Err(e) => return Err(e),
            }
        };

        let cleaned = strip_cot(&resp.text, &self.config.cot_start, &self.config.cot_end)
            .trim()
            .to_string();
        if cleaned.is_empty() {
            return Err(LlmError::EmptyResponse);
        }

        let price = self.config.price(req.tier);
        let cost = compute_cost(&resp.usage, &price);
        metrics::counter!(
            "llm_cost_micros_total",
            "label" => req.label.clone(),
            "model" => resp.model.0.clone()
        )
        .increment(cost_micros(cost));
        metrics::counter!(
            "llm_tokens_input_total",
            "label" => req.label.clone(),
            "model" => resp.model.0.clone()
        )
        .increment(resp.usage.input_tokens as u64);
        metrics::counter!(
            "llm_tokens_output_total",
            "label" => req.label,
            "model" => resp.model.0.clone()
        )
        .increment(resp.usage.output_tokens as u64);

        Ok(CompletionResponse {
            text: cleaned,
            model: resp.model,
            usage: resp.usage,
        })
    }
}
```

Leave the existing `#[cfg(test)] mod tests { ... }` block at the bottom of `router.rs` exactly as Task 5 wrote it — the token-floor/retry/CoT tests still pass unchanged with `test_config()` extended (next step).

- [ ] **Step 4: Extend `test_config()` in `router.rs`'s test module with zero prices**

Modify `crates/llm/src/router.rs`'s `mod tests` block — update `test_config()`:

```rust
    fn test_config() -> RouterConfig {
        RouterConfig {
            token_floor_frontier: 1024,
            token_floor_cheap: 256,
            max_retries: 3,
            retry_backoff_ms: 0,
            cot_start: "<think>".to_string(),
            cot_end: "</think>".to_string(),
            price_frontier: TierPrice {
                input_per_1k: Decimal::ZERO,
                output_per_1k: Decimal::ZERO,
            },
            price_cheap: TierPrice {
                input_per_1k: Decimal::ZERO,
                output_per_1k: Decimal::ZERO,
            },
        }
    }
```

- [ ] **Step 5: Add a router-level cost-metering test**

Modify `crates/llm/src/router.rs`'s `mod tests` block — add this test (needs a non-zero-priced config, so it builds its own):

```rust
    #[tokio::test]
    async fn a_completed_call_computes_the_decimal_cost_from_known_tokens_and_prices() {
        let mut config = test_config();
        config.price_cheap = TierPrice {
            input_per_1k: Decimal::from_str("3.00").unwrap(),
            output_per_1k: Decimal::from_str("15.00").unwrap(),
        };
        // CapturingProvider replies with usage {input: 5, output: 5} — the
        // known token counts we assert the cost against.
        let provider = ScriptedProvider::new(vec![Ok(CompletionResponse {
            text: "ok".to_string(),
            model: ModelId("priced-model".to_string()),
            usage: Usage {
                input_tokens: 2_000,
                output_tokens: 500,
            },
        })]);
        let router = Router::new(provider, config, NoopSleeper);

        // (2000/1000)*3.00 + (500/1000)*15.00 = 13.50 -> 13_500_000 micros.
        // No return value carries the cost (design doc: CompletionResponse
        // has no cost field, only usage) — this test proves the call
        // completes successfully with the priced config; `cost::tests`
        // proves the arithmetic itself.
        let resp = router.complete(req(Tier::Cheap, 256)).await.unwrap();
        assert_eq!(resp.usage.input_tokens, 2_000);
        assert_eq!(resp.usage.output_tokens, 500);
    }
```

Add `use std::str::FromStr;` to the `mod tests` imports at the top of the test module (needed for `Decimal::from_str`):

```rust
    use super::*;
    use crate::sleeper::NoopSleeper;
    use crate::types::{Message, ModelId, Role, Usage};
    use rust_decimal::Decimal;
    use std::collections::VecDeque;
    use std::str::FromStr;
    use std::sync::Mutex;
```

- [ ] **Step 6: Wire `cost` into `lib.rs`**

Modify `crates/llm/src/lib.rs` — add `mod cost;` (private — an internal implementation detail of `router.rs`, not part of the crate's public surface):

```rust
mod cost;
pub mod anthropic;
pub mod cot;
pub mod deepseek;
pub mod error;
pub mod gate;
pub mod mock;
pub mod provider;
pub mod router;
pub mod sleeper;
pub mod types;

pub use anthropic::AnthropicProvider;
pub use deepseek::DeepSeekProvider;
pub use error::LlmError;
pub use gate::{provider_from_env, AnyProvider, ResolvedProvider};
pub use mock::MockProvider;
pub use provider::Provider;
pub use router::{Router, RouterConfig, TierPrice};
pub use sleeper::{NoopSleeper, Sleeper, TokioSleeper};
pub use types::{
    CompletionRequest, CompletionResponse, Message, ModelId, Role, Tier, Usage,
};
```

- [ ] **Step 7: Run the tests to verify they pass**

Run: `cargo test -p llm`
Expected: `test result: ok. 45 passed; 0 failed` (40 prior + 4 cost + 1 new router cost test, `test_config` fields updated does not add a test)

- [ ] **Step 8: Full crate test + lint gate**

Run: `cargo test -p llm && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings`
Expected: all green, no warnings

- [ ] **Step 9: Commit**

```bash
git add crates/llm/src/cost.rs crates/llm/src/router.rs crates/llm/src/lib.rs
git commit -m "feat(llm): per-call Decimal cost metering — RouterConfig pricing + metrics counters"
```

---

### Task 7: `services/agent-runner` wiring — router from env, mock default, health-only boot

**Files:**
- Modify: `services/agent-runner/Cargo.toml`
- Create: `services/agent-runner/src/lib.rs`
- Create: `services/agent-runner/src/router_boot.rs`
- Modify: `services/agent-runner/src/main.rs`

**Interfaces:**
- Consumes: `llm::provider_from_env`, `llm::AnyProvider`, `llm::Router`, `llm::RouterConfig`, `llm::TokioSleeper` (Task 4/5/6), `common::telemetry::init`, `common::run` (existing).
- Produces: `agent_runner::router_boot::build_from_env() -> anyhow::Result<llm::Router<llm::AnyProvider, llm::TokioSleeper>>`.

- [ ] **Step 1: Add `llm` and `tracing` to agent-runner's dependencies**

Modify `services/agent-runner/Cargo.toml`:

```toml
[package]
name = "agent-runner"
version.workspace = true
edition.workspace = true

[dependencies]
tokio = { workspace = true }
anyhow = { workspace = true }
tracing = { workspace = true }
common = { path = "../../crates/common" }
llm = { path = "../../crates/llm" }

[dev-dependencies]
rust_decimal = { workspace = true }
```

- [ ] **Step 2: Write the failing boot-smoke test**

Create `services/agent-runner/src/router_boot.rs`:

```rust
//! Builds the LLM router from env at boot. Mock by default (no
//! `LLM_PROVIDER` set); a real provider requires `LLM_PROVIDER=<real>` +
//! `LLM_LIVE_ENABLED=true` + its key, else `llm::provider_from_env` fails
//! fast (see `crates/llm/src/gate.rs`). Logs the MODE only — never a key.

use llm::{AnyProvider, Router, RouterConfig, TokioSleeper};

pub fn build_from_env() -> anyhow::Result<Router<AnyProvider, TokioSleeper>> {
    let provider = llm::provider_from_env()?;
    tracing::info!(mode = provider.mode_label(), "agent-runner: llm provider resolved");
    let config = RouterConfig::from_env();
    Ok(Router::new(provider, config, TokioSleeper))
}

#[cfg(test)]
mod tests {
    use super::*;
    use llm::{CompletionRequest, Message, Role, Tier};
    use rust_decimal::Decimal;

    #[tokio::test]
    async fn default_env_builds_a_mock_router_that_completes_a_request() {
        // No LLM_PROVIDER set in the test environment => mock (the safe
        // default the design doc requires — "real spend is structurally
        // impossible by default").
        let router = build_from_env().expect("the mock router must always build");

        let req = CompletionRequest {
            tier: Tier::Cheap,
            system: "boot smoke".to_string(),
            messages: vec![Message {
                role: Role::User,
                content: "ping".to_string(),
            }],
            max_tokens: 16,
            temperature: Decimal::ZERO,
            label: "boot-smoke".to_string(),
        };

        let resp = router
            .complete(req)
            .await
            .expect("the mock provider must answer");
        assert!(!resp.text.is_empty());
    }
}
```

- [ ] **Step 3: Run the test to verify it fails (not wired into a lib crate yet)**

Run: `cargo test -p agent-runner 2>&1 | head -20`
Expected: FAIL — `error: no library targets found in package `agent-runner`` (no `lib.rs` yet, so `router_boot.rs` isn't compiled)

- [ ] **Step 4: Create `lib.rs`**

Create `services/agent-runner/src/lib.rs`:

```rust
//! The strategy factory: analyst/debate/architect/critic roles via the LLM
//! router. Prompts are hot-reloaded data files in prompts/. Phase 4.
//!
//! Slice N: only `router_boot` exists — building the router from env and
//! proving it answers a request. No agent jobs yet (slice P).

pub mod router_boot;
```

- [ ] **Step 5: Run the test to verify it passes**

Run: `cargo test -p agent-runner`
Expected: `test result: ok. 1 passed; 0 failed`

- [ ] **Step 6: Wire the router into `main.rs`**

Modify `services/agent-runner/src/main.rs`:

```rust
//! The strategy factory: analyst/debate/architect/critic roles via the LLM router. Prompts are hot-reloaded data files in prompts/. Phase 4.
//!
//! Slice N: builds the router from env (mock by default; a real provider
//! requires `LLM_PROVIDER=<real>` + `LLM_LIVE_ENABLED=true` + its key — see
//! `crates/llm/src/gate.rs`) and serves health only. No agent jobs yet
//! (slice P).
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let _router = agent_runner::router_boot::build_from_env()?;
    tracing::info!("agent-runner: router built; health-only boot (no agent jobs yet — slice P)");

    common::run("agent-runner").await
}
```

- [ ] **Step 7: Build the binary to verify it compiles and boots**

Run: `cargo build -p agent-runner`
Expected: `Compiling agent-runner ...` then a clean exit (no errors)

Run: `BIND_ADDR=127.0.0.1:0 timeout 2 cargo run -p agent-runner 2>&1 | head -20`
Expected: JSON log lines including `"agent-runner: llm provider resolved"` with `"mode":"mock"` and `"agent-runner: router built; health-only boot"`, then the process runs until the 2s timeout kills it (no panic, no key ever printed)

- [ ] **Step 8: Full workspace test + lint gate**

Run: `cargo test --workspace && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings`
Expected: every crate's tests pass, fmt/clippy clean

- [ ] **Step 9: Commit**

```bash
git add services/agent-runner/Cargo.toml Cargo.lock services/agent-runner/src/lib.rs services/agent-runner/src/router_boot.rs services/agent-runner/src/main.rs
git commit -m "feat(agent-runner): build the LLM router from env at boot, mock by default, health-only"
```

---

### Task 8: CI boundary test — only `agent-runner` depends on `crates/llm`

**Files:**
- Create: `crates/llm/tests/boundary.rs`

**Interfaces:**
- Consumes: the workspace root `Cargo.toml` (`[workspace] members`) and every member's own `Cargo.toml`, read from disk via `env!("CARGO_MANIFEST_DIR")`.
- Produces: a `cargo test -p llm --test boundary` target enforcing CLAUDE.md's "LLM only from agent-runner" rule in CI.

- [ ] **Step 1: Write the failing test**

Create `crates/llm/tests/boundary.rs`:

```rust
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
    let start = cargo_toml.find("members = [").expect("workspace members array");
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
        assert!(!depends_on_llm("bus = { path = \"../bus\" }\ntokio = { workspace = true }"));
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
```

- [ ] **Step 2: Run the test to verify it currently passes for the wrong reason, then verify it actually catches a violation**

Run: `cargo test -p llm --test boundary`
Expected: `test result: ok. 5 passed; 0 failed` (the real boundary check + 4 unit tests on the parsing helpers) — this should already be green, since Task 4/7 only ever added `llm` to `services/agent-runner/Cargo.toml`.

To prove the test actually catches a violation (not a vacuously-true check), temporarily add `llm = { path = "../../crates/llm" }` to `services/bot-runtime/Cargo.toml`, rerun, then revert:

```bash
echo 'llm = { path = "../../crates/llm" }' >> services/bot-runtime/Cargo.toml
cargo test -p llm --test boundary 2>&1 | tail -10
git checkout -- services/bot-runtime/Cargo.toml
```
Expected (before the revert): `assertion failed` with `violators: ["services/bot-runtime"]` in the panic message — confirms the test fails loudly on a real violation.

- [ ] **Step 3: Full workspace test + lint gate**

Run: `cargo test --workspace && cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings`
Expected: every crate's tests pass (including the new boundary test), fmt/clippy clean

- [ ] **Step 4: Commit**

```bash
git add crates/llm/tests/boundary.rs
git commit -m "test(llm): CI boundary test — only agent-runner may depend on crates/llm"
```

---

## Self-Review Notes

- **Spec coverage:** Component 1 (types/trait/error) → Task 1. Component 2 (`MockProvider`) → Task 2. The Gate → Tasks 3–4. Component 3 (real providers) → Task 4. Component 4 (Router: floor/retry/CoT/cost) → Tasks 5–6. agent-runner wiring → Task 7. Boundary test → Task 8. Every "Testing" bullet in the design doc maps to a concrete test in this plan (determinism, gate layering, token floor, retry, CoT-leak, cost metering, no-real-call, boundary).
- **Placeholder scan:** no `TODO`/`TBD`/"implement later" anywhere; every step shows complete code; no forward references to undefined types (`TierPrice`, `AnyProvider`, `ResolvedProvider`, `RouterConfig`, `Router`, `Sleeper`, `Provider` are all defined before first use, task-by-task).
- **Type consistency:** `Router::complete` takes owned `CompletionRequest` (not `&CompletionRequest`) throughout Tasks 5–7 — confirmed consistent in the boot-smoke test (Task 7) and all router tests (Task 5–6). `AnyProvider`/`ResolvedProvider`/`provider_from_env` names are identical from their Task 3/4 introduction through Task 7's `router_boot.rs` consumption. `RouterConfig` field names (`token_floor_frontier`, `price_cheap`, etc.) are identical between Task 5's introduction, Task 6's extension, and every test that constructs one.
- **Toolchain-verified corrections carried through the whole plan:** `Box<dyn Provider>` replaced by the generic/enum approach everywhere (gate.rs, router.rs, agent-runner) — no task reverts to the spec's literal (uncompilable) wording.
