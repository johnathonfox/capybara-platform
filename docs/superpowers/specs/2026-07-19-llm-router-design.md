# Phase 4 Slice N — LLM router + provider abstraction + mock/gate layer — Design

**Status:** approved (brainstorming), ready for implementation plan.
**Branch:** `phase-4-llm-router` (stacked on `phase-3-registry-promotion`).
**Depends on:** `crates/common` (env config helpers), `services/agent-runner`
(the only consumer of the new crate). Slice N of Phase 4 — the FIRST slice.

## Goal

The phase-4 foundation: a provider-abstracted LLM router whose **default is a
deterministic `MockProvider` (no network, no spend)**, with real Anthropic /
DeepSeek providers wired but structurally gated OFF, plus router hygiene and
per-call cost metering. No agent logic (slice P); **no real API spend is possible
under default config.**

## Non-negotiable constraints (inherited)

- **LLMs only from agent-runner (CLAUDE.md `Do not`).** All LLM/router/model-API
  code lives in the new `crates/llm`, depended on ONLY by
  `services/agent-runner`. A CI test asserts no other crate imports it.
- **LLMs propose, deterministic systems execute (principle #1).** This slice is
  pure transport — it produces model completions; nothing here touches an order
  path or authors/executes a spec.
- **Real calls gated OFF by default; confirm before spend.** `LLM_PROVIDER`
  defaults to `mock`. Real spend is structurally impossible under default config
  (see The Gate). API keys are read from env, **never logged/printed**.
- **Money is never a float.** Per-call cost is `rust_decimal::Decimal`
  (`tokens × per-model price`); token counts are integers.
- **Determinism.** `MockProvider` is a pure function of the request; router
  hygiene decisions (token-floor, retry count, CoT-strip) are deterministic; the
  retry backoff **sleep is injected** so tests never actually wait.
- **No proto change.** No contract/topic/schema touched.
- **Config via env, no secrets in code (CLAUDE.md).** Provider selection, model
  ids, prices, and the live gate are all env/config — no constants in code.

## Component 1 — Provider trait + request/response types

```rust
pub enum Tier { Frontier, Cheap }            // ADR-14: frontier for architect/debate, cheap for analyst bulk
pub struct ModelId(pub String);             // e.g. "claude-...", "deepseek-v4-..."
pub struct Message { pub role: Role, pub content: String }   // Role: System|User|Assistant
pub struct CompletionRequest {
    pub tier: Tier,
    pub system: String,
    pub messages: Vec<Message>,
    pub max_tokens: u32,
    pub temperature: Decimal,               // Decimal, not f64
    pub label: String,                      // caller tag (strategy id / role) for cost metering
}
pub struct Usage { pub input_tokens: u32, pub output_tokens: u32 }
pub struct CompletionResponse { pub text: String, pub model: ModelId, pub usage: Usage }

#[allow(async_fn_in_trait)]                  // internal, never a cross-crate dyn API (same posture as slice L/M)
pub trait Provider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError>;
}
```
`LlmError` (`thiserror`): `Http`, `Status(u16, String)`, `Throttled`, `Parse`,
`EmptyResponse`, `Misconfig(String)`.

## Component 2 — `MockProvider` (DEFAULT, deterministic)

Returns a deterministic response as a pure function of the request (a fixture map
keyed by `label`/`tier`, falling back to a templated echo). No network, no RNG, no
wall clock. `usage` is a deterministic function of input length; cost = 0. This is
what CI and the agent pipeline (slice P) run against, so the whole factory is
testable and reproducible without spending a cent.

## Component 3 — real providers (wired, gated OFF)

- `AnthropicProvider` — Anthropic Messages API via `reqwest` (rustls), key from
  `ANTHROPIC_API_KEY`.
- `DeepSeekProvider` — DeepSeek **V4** pinned (ADR-13: legacy `deepseek-chat`/
  `reasoner` ids retire 2026-07-24) on a US host, key from `DEEPSEEK_API_KEY`.
- Both implement `Provider`. The code exists and compiles, but is **never
  constructed** under default config. Keys never appear in logs/errors/Debug.
- **Bedrock (Claude failover) and Gemini (dormant)** are config placeholders only
  — not implemented in slice N. Multi-provider failover is deferred.

## The Gate (layered — real spend structurally impossible by default)

`provider_from_env() -> Result<Box<dyn Provider>, LlmError>`:
- `LLM_PROVIDER` unset or `"mock"` → `MockProvider`. Always safe.
- `LLM_PROVIDER = "anthropic" | "deepseek"` → build the real provider **only if**
  `LLM_LIVE_ENABLED == true` **AND** the matching key env var is present.
  Otherwise **fail-fast** with `LlmError::Misconfig` (a real provider requested
  without the live flag/key is a boot error — never silently live, never silently
  downgraded to mock, so the operator's intent can't be quietly subverted either
  way).
- Any other `LLM_PROVIDER` value → `Misconfig`.

Mirrors core-api's `SUBMIT_ENABLED=false`-by-default arming pattern. Flipping to
live is a values-file/env change, never a code change — and I confirm with the
human before any real call.

## Component 4 — the Router

`Router { provider: Box<dyn Provider>, config: RouterConfig }` where
`RouterConfig` (from env) maps each `Tier` → a `ModelId` per provider and carries
the hygiene knobs + per-model prices. `Router::complete(req)`:
1. Resolve the model id for `req.tier`.
2. **Token-floor:** raise `req.max_tokens` to at least the configured floor for
   that tier (reasoning models return empty strings on a tiny budget).
3. Call the provider with **adaptive retry**: on `Throttled` (or a 429), retry up
   to N times with backoff via an **injected `Sleeper`** (a no-op in tests); a
   non-throttle error propagates immediately; exhausted retries → error.
4. **CoT-leak validator:** strip/reject leaked chain-of-thought (`<think>…</think>`
   or the configured markers) from the response text; an empty post-strip
   response → `EmptyResponse`.
5. **Cost metering:** compute `cost = (input_tokens × in_price + output_tokens ×
   out_price)` as `Decimal`, emit a `metrics` counter/histogram tagged by
   `req.label` + model, and return the `CompletionResponse` (with usage).

## agent-runner wiring

`services/agent-runner` gains `crates/llm` as a dependency and builds a `Router`
from env at boot (mock by default), logs the provider MODE (`"mock"` /
`"anthropic (live)"` — never the key), and serves health via
`common::run_service` (mirrors bot-runtime's safe-idle boot). No scheduled agent
jobs yet (slices P/R). A boot smoke confirms the mock router completes a request.

## Testing

- `MockProvider` determinism (same request → same response, run-twice-identical).
- **The gate:** default env → `MockProvider` built, no real provider constructed;
  `LLM_PROVIDER=anthropic` without `LLM_LIVE_ENABLED` → `Misconfig` boot error;
  `LLM_PROVIDER=deepseek` + `LLM_LIVE_ENABLED=true` + key present → builds the real
  provider **but no network call is made in the test** (construction only).
- **Token-floor:** a request with `max_tokens` below the floor is raised to it.
- **Retry:** a fake provider returning `Throttled` then `Ok` → router retries
  (injected no-op sleeper) and succeeds; always-`Throttled` → error after N.
- **CoT-leak:** a response containing `<think>…</think>` → stripped; a
  strip-to-empty response → `EmptyResponse`.
- **Cost metering:** a completed call records the Decimal cost tagged by label
  (assert the computed cost from known token counts × known prices).
- **NO real API call anywhere in the suite** — every test uses `MockProvider` or a
  fake `Provider`. CI never spends.
- **Boundary test:** a test/CI check asserting only `agent-runner` depends on
  `crates/llm`.

## Out of scope (YAGNI / later slices)

- Prompt loading / hot-reload + injection guardrails (slice O).
- The agent roster + pipeline (analyst → debate → architect → risk critic) (slice P).
- Promotion-pipeline integration / registry submission (slice Q).
- Scheduling / batch orchestration / telemetry aggregation (slice R).
- Bedrock/Gemini providers + multi-provider failover (dormant; a later refinement).
- Any real LLM API call (gated OFF; confirm-before-spend).
