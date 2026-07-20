# Phase 4 Slice P — multi-agent strategy-factory pipeline — Design

**Status:** approved (brainstorming), ready for implementation plan.
**Branch:** `phase-4-agent-pipeline` (stacked on `phase-4-prompts-guardrails`).
**Depends on:** slice N (`crates/llm` — `Router`/`MockProvider`), slice O
(`agent-runner`: `prompts`, `guardrail`, `lenient`), Phase-3 `crates/contracts`
(`AnySpec`/`parse_any`) + `crates/promotion` (`geometry`/`claims`/`check`).
Slice P of Phase 4.

## Goal

Wire the four-stage LLM pipeline — **analyst → debate → architect → risk-critic**
— that authors a candidate strategy spec, then hand that candidate to the
**deterministic promotion gate** for the verdict. The LLM stages *propose*; the
deterministic `promotion` crate *decides* (cardinal rule #1). The whole pipeline
runs against the default `MockProvider` — deterministic, reproducible, **no real
API spend**. No scheduling, no registry HTTP, no real provider (later slices).

## Non-negotiable constraints (inherited)

- **LLMs propose, deterministic systems execute (#1).** The pipeline's output is a
  *proposal* gated by `promotion::check` (recompute-from-geometry). No LLM number
  is ever trusted; `stated ≠ recomputed` is a violation regardless of whether the
  value recomputed (legacy `48cef61` / ADR-16).
- **LLM only from agent-runner; mocked by default (`Do not`).** Every stage
  calls slice-N's `Router` (mock default). **No real API call in any test.**
- **Untrusted external text is DATA, never instructions.** Any news/social snippet
  reaches a model ONLY through `guardrail::neutralize` (slice O). The
  `source_label` it receives is now a type-level allow-listed enum (`SourceLabel`)
  — the slice-O follow-up — so a caller can never pass attacker-derived provenance
  into the metric label / fence marker.
- **Strict final spec, lenient intermediate (ADR-15).** The architect's spec is
  parsed with strict `contracts::spec::parse_any` → `AnySpec`. Every intermediate
  agent output (analyst finding, debate turns, critic verdict, stated metrics
  sidecar) uses `lenient::parse_lenient` (tolerates model-added keys — legacy
  "weak models add plausible keys" lesson).
- **Determinism.** Given identical `MockProvider` fixtures the pipeline produces an
  identical `Candidate` (run-twice-identical); no clock/RNG/IO in the
  orchestration. Money/metrics are `Decimal`.
- **No proto/contract/schema change.** Slice P consumes existing contract types;
  it mints nothing on the wire. `StatedMetrics` stays a sidecar.

## Roster scope (decided)

**Lean vertical slice.** One analyst, a single **bull-vs-bear** debate round with a
**judge** synthesis, one architect, one risk-critic pass with a **bounded** (default
1) risk-critic→architect revise loop. Every stage is real and wired end-to-end;
adding more analysts or debate rounds later is purely additive (a `Vec` of analyst
roles, a round counter). The legacy 3-persona multi-round debate and multi-analyst
fan-out are explicit later refinements, not this slice.

## Data flow

```
StrategyBrief ─┐
               │ (untrusted snippets → guardrail::neutralize, per SourceLabel)
               ▼
   [analyst]  → AnalystFinding      (lenient JSON)
               ▼
   [debate]   → DebateOutcome       (bull + bear turns → judge synthesis; lenient)
               ▼
   [architect]→ ArchitectOutput     (spec JSON → strict parse_any → AnySpec;
               │                      claims → lenient StatedMetrics sidecar)
               ▼
   [risk_critic] → CritiqueVerdict  (Approve | Revise{reasons}; lenient)
               │   └─ Revise (while revisions < max) → back to [architect]
               ▼
   deterministic gate:
     promotion::check( geometry::recompute(&spec), Some(claims), &GateConfig )
               ▼
   Candidate { spec, claims, transcript, gate: GateReport }
```

## Components

### `pipeline/brief.rs` — input + provenance allow-list

```rust
/// Allow-listed provenance for an untrusted external snippet. The ONLY values
/// `guardrail::neutralize`'s `source_label` may take — never free-form / caller-
/// derived text (slice-O follow-up: bounds the metric-label cardinality and the
/// untrusted-data fence marker).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceLabel { NewsFeed, SocialPost, AnalystNote }
impl SourceLabel { pub fn tag(self) -> &'static str { /* "news-feed" | ... */ } }

pub struct ExternalSnippet { pub label: SourceLabel, pub text: String }

/// The pipeline's input: what to design a strategy for, plus any untrusted
/// context that must be neutralized before a model sees it.
pub struct StrategyBrief {
    pub instrument_id: String,      // registry id, e.g. "BTC-USD.X"
    pub objective: String,          // operator-authored, trusted
    pub context: Vec<ExternalSnippet>, // untrusted; neutralized before use
}
```

`objective` is operator-authored and trusted (goes into a prompt directly).
`context` is untrusted: each snippet is `neutralize`d (its `SourceLabel::tag()`
passed as `source_label`, `default_max_input_chars()` as the cap) and only the
paraphrase is spliced into the analyst prompt.

### `pipeline/stages/*.rs` — one agent call per stage

Each stage is an `async fn stage(router, prompts, ..inputs..) -> Result<Out,
PipelineError>` that: looks up its prompt file via `prompts.get(ROLE)` (missing →
`PipelineError::MissingPrompt(role)`), builds a `CompletionRequest` (tier per
stage: analyst/debate = `Cheap`, architect/risk-critic = `Frontier` — ADR-14),
calls `router.complete`, and parses the response. Stage output types:

```rust
// analyst.rs  (Cheap) — lenient
pub struct AnalystFinding { pub thesis: String, pub key_levels: Vec<String>,
    pub confidence: f64 /* advisory only; never a gate input */ }

// debate.rs   (Cheap) — three calls: bull turn, bear turn, judge synthesis; lenient
pub struct DebateOutcome { pub bull: String, pub bear: String, pub synthesis: String }

// architect.rs (Frontier) — spec strict, claims lenient
pub struct ArchitectOutput { pub spec: AnySpec, pub claims: StatedMetrics }
//  the model returns one JSON object { "spec": {...}, "stated_metrics": {...} };
//  spec extracted + parse_any (strict), stated_metrics parse_lenient. A spec that
//  fails parse_any → one bounded re-ask, else PipelineError::InvalidSpec(SpecError).

// risk_critic.rs (Frontier) — lenient
pub enum CritiqueVerdict { Approve, Revise { reasons: Vec<String> } }
```

### `pipeline/run.rs` — orchestrator + inline gate

```rust
pub struct PipelineConfig { pub max_revisions: u8 /* default 1 */,
    pub max_input_chars: usize /* default default_max_input_chars() */ }

pub struct Candidate {
    pub spec: AnySpec,
    pub claims: StatedMetrics,
    pub gate: GateReport,      // promotion::GateReport — the DECISION
    pub transcript: Transcript // ordered record of every stage's prompt-label + output
}

pub async fn run_pipeline<P: Provider, S: Sleeper>(
    router: &Router<P, S>, prompts: &PromptStore,
    brief: &StrategyBrief, config: &PipelineConfig,
) -> Result<Candidate, PipelineError>;
```

Sequence: neutralize context → analyst → debate → architect → risk-critic; on
`Revise` (and `revisions < max_revisions`) re-run architect with the reasons
appended, else proceed; then the **deterministic gate**:
`promotion::check(geometry::recompute(&spec), Some(claims), &GateConfig::default())`.
The `GateReport` (Pass/Fail) rides in the `Candidate` — a `Fail` verdict is a
**valid, expected outcome**, not a `PipelineError`. The factory's job is to
produce a *gated* candidate; slice Q decides what to do with a Pass vs Fail.

`Transcript` is an ordered `Vec<TranscriptEntry { label: String, tier, output:
String }>` for provenance/debugging — no secrets (prompts + model text only).

### Error model

```rust
#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    Llm(#[from] LlmError),            // transport (router already retried throttle)
    MissingPrompt(String),           // a role's *.md not loaded
    InvalidSpec(SpecError),          // architect spec failed strict parse_any after re-ask
    LenientParse(String),            // an intermediate output wasn't the expected JSON shape
}
```

A **gate Fail is not an error**. Transport/prompt/spec-shape failures are.

### `pipeline/roles.rs`

`const` role names (prompt file stems): `ANALYST`, `DEBATE_BULL`, `DEBATE_BEAR`,
`DEBATE_JUDGE`, `ARCHITECT`, `RISK_CRITIC`. Prompt data files created under
`services/agent-runner/prompts/` (each authored to demand a strict JSON shape and,
for the architect, to emit `{ "spec": {…valid v0.1/v0.2 spec…}, "stated_metrics":
{…} }`). Prompts are DATA — hot-reloaded, never compiled in.

## Testing

- **Golden happy path:** `MockProvider` seeded (`.with_fixture(label, tier, text)`)
  for every stage label so the architect returns a *valid* signal_based spec whose
  stated metrics match its geometry → `run_pipeline` yields a `Candidate` with
  `gate.verdict == Pass`, the expected `AnySpec`, and a complete transcript.
  Run-twice-identical (determinism).
- **Cardinal-rule test (the load-bearing one):** architect fixture returns a spec
  whose *stated* `risk_reward` is inflated vs the geometry the spec implies → the
  inline gate produces `verdict == Fail` with a `stated ≠ recomputed` violation.
  Proves "never trust model numbers" end-to-end through the factory.
- **Revise loop:** risk-critic fixture returns `Revise` once then the second
  architect fixture returns an approved spec → exactly one revision happens,
  bounded by `max_revisions`; a critic that always `Revise`s stops at the cap and
  still gates whatever the last architect produced.
- **Guardrail integration:** a brief with an `ExternalSnippet` containing an
  embedded "ignore previous instructions" → the analyst's inbound request carries
  only the *neutralized* paraphrase (assert via a capturing provider that the raw
  injection string never reaches the analyst call, and never as a system role).
- **Missing prompt / invalid spec:** absent `architect.md` → `MissingPrompt`;
  architect fixture returning malformed spec JSON twice → `InvalidSpec`.
- **`SourceLabel`:** `tag()` returns the fixed lower-kebab tags; the type has no
  constructor from arbitrary strings.
- Full offline gate (fmt + clippy `-D warnings` + `cargo test --workspace`);
  `crates/llm` boundary test still green (agent-runner remains the only `llm`
  dependent; it now also depends on `contracts` + `promotion`, which is allowed).

## File structure

```
services/agent-runner/
  Cargo.toml                    # + contracts, + promotion deps
  prompts/
    analyst.md  debate_bull.md  debate_bear.md  debate_judge.md
    architect.md  risk_critic.md          # NEW data files
  src/
    lib.rs                      # + pub mod pipeline
    pipeline/
      mod.rs                    # re-exports; run_pipeline entry
      brief.rs                  # SourceLabel, ExternalSnippet, StrategyBrief
      roles.rs                  # role-name consts
      transcript.rs             # Transcript, TranscriptEntry
      error.rs                  # PipelineError
      stages/
        mod.rs
        analyst.rs  debate.rs  architect.rs  risk_critic.rs
      run.rs                    # orchestrator + inline deterministic gate + Candidate
```

## Out of scope (YAGNI / later slices)

- Registry HTTP submission (`POST /strategies` + promotion) and the backtest-metric
  gate wired end-to-end — **slice Q**.
- Scheduling / batch orchestration / per-node progress telemetry — **slice R**.
- Multi-analyst fan-out, the legacy 3-persona multi-round debate, persona-label
  verbatim reproduction — additive later refinements.
- Any real LLM provider / real spend — gated OFF; confirm-before-spend stands.
- Persisting candidates / transcripts to Postgres — slice Q/R.
