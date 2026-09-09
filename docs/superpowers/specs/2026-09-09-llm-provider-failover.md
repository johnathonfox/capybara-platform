# LLM provider failover, and the OpenAI-compatible vendor set

**Status:** part shipped 2026-09-09 (vendor generalisation, Kimi, reasoning-model
handling, provider flip); the failover chain itself is DESIGNED, NOT BUILT.
**Supersedes:** the "Multi-provider failover is deferred" line in
`2026-07-19-llm-router-design.md` — this is that deferred refinement.

## Why now

The factory was down for 20 days and nobody noticed, because a dead factory and
an idle factory look identical from outside.

- No `strategy_promotions` row has been written since **2026-08-20**.
- On 2026-09-09 the scheduler was running fine on its hourly tick and failing
  **every** brief: 15 consecutive cycles of `CycleStats { approved: 0,
  rejected: 0, dry_run: 0, error: 6, skipped: 0 }`, 90 failed calls.
- Cause: `provider returned 400: "Your credit balance is too low to access the
  Anthropic API."`

`LLM_PROVIDER` selects exactly one provider. A credit-balance 400 is
`LlmError::Status(400, _)`, which is not `Throttled`, so the router's retry loop
does not fire and there is nowhere else to go. **One vendor's billing state is a
single point of failure for the entire strategy factory.**

The DeepSeek key sitting in the same Secret answered `HTTP 200` on the first try
when tested by hand. Every one of those 90 failures was avoidable.

## What shipped on 2026-09-09

### 1. `deepseek.rs` → `openai_compat.rs`

DeepSeek and Kimi speak byte-identical wire format: bearer auth,
`POST {base}/chat/completions`, `{model, max_tokens, temperature, messages}` in,
`choices[].message.content` + `usage.{prompt,completion}_tokens` out. The old
`DeepSeekProvider` was **already** a generic OpenAI-compatible client with a
configurable `base_url` and model ids — it was misnamed, not vendor-specific.

`Vendor` now carries the only things that actually differ:

| Vendor | env prefix | default base URL | frontier | cheap |
|---|---|---|---|---|
| `DeepSeek` | `DEEPSEEK` | `https://api.deepseek.com` | `deepseek-v4-pro` | `deepseek-v4-flash` |
| `Kimi` | `MOONSHOT` | `https://api.moonshot.ai/v1` | `kimi-k3` | `kimi-k2.6` |

`LLM_PROVIDER` accepts `kimi` or `moonshot`; the env prefix follows the vendor
(`MOONSHOT_API_KEY`), because that is what their docs say and what the first
operator to supply a key actually wrote. An earlier revision used `KIMI_*` for
consistency with the model names, and the mismatch immediately produced a false
"invalid key" diagnosis against a perfectly good credential.

Adding a fourth OpenAI-compatible vendor is a `Vendor` variant plus one key
parameter on `resolve` — never a new HTTP client and never a new `AnyProvider`
arm. Kimi's base URL carries a `/v1` that DeepSeek's does not; a test pins the
fully-joined URL because that is the single easiest thing to get wrong.

Moonshot's own docs call the credential `MOONSHOT_API_KEY`; this repo reads
`KIMI_API_KEY` so every knob for the vendor shares one prefix. Same secret,
different variable name — stated here because it will otherwise be rediscovered.

### 2. Reasoning models are handled, and named

Both vendors' frontier models return chain-of-thought in a **separate**
`reasoning_content` field beside the answer in `content`. The provider reads
`content` only, so CoT is dropped at the boundary by construction — pinned by a
test that asserts a `SECRET-COT-MUST-NOT-LEAK` sentinel never reaches the caller.

The failure mode worth naming is `content` empty while `reasoning_content` is
populated: a reasoning model that spends its whole budget thinking. That is what
took down the 2026-08-19 DeepSeek attempt, where it surfaced as a bare "empty
response after processing". It is now `LlmError::ReasoningOnly { vendor,
reasoning_chars }` — a different error because it has a different fix (raise
`max_tokens`, or use the cheap tier). It carries the CoT's *length*, never its
text, and no key.

### 3. The CoT strip reports its truncation

`strip_cot` drops the tail on an unterminated start marker so a partial CoT can
never leak. That behaviour is correct and is **unchanged**. What was wrong is
that it was silent: on 2026-08-19 it truncated a DeepSeek response to 194 chars,
which surfaced downstream as `lenient parse failed: EOF while parsing a string
at line 1 column 194` — indistinguishable from a JSON bug.

`strip_cot` now returns `Stripped { text, unterminated }`. The router WARNs with
the kept/raw lengths and the marker, and increments
`llm_cot_unterminated_total{label,model}`. A recurrence now explains itself.

### 4. Provider flipped to DeepSeek

`LLM_PROVIDER=deepseek` in the local overlay. Re-measured the same day: both V4
model ids answer 200, both return a populated `content` (541/555 chars,
`finish_reason=stop`) plus a separate `reasoning_content`, and **neither emits an
inline `<think>` marker**, so `cot.rs` is a no-op on them. The two 2026-08-19
blockers are understood, and both are now instrumented rather than silent.

### 5. Vendors differ in accepted VALUES, not just in endpoint

The wire *format* is identical across OpenAI-compatible vendors; the accepted
*values* are not, and that is where a shared provider actually earns its
per-vendor policy hooks.

**Kimi rejects every temperature but 1**: `400 invalid temperature: only 1 is
allowed for this model`, on both `kimi-k3` and `kimi-k2.6`. Every pipeline stage
requests `Decimal::ZERO` deliberately, so without an override Kimi fails 100% of
calls — it would have looked like a broken integration rather than a vendor
constraint. `Vendor::temperature_override()` forces 1.0 for Kimi and leaves
DeepSeek alone, pinned by a test asserting both halves.

**Consequence worth stating plainly:** on Kimi the platform does not get the
low-temperature stability it asks for everywhere else, so identical prompts vary
more. That is a genuine input to failover ORDER — a deterministic-ish vendor
should be preferred ahead of a forced-sampling one — and it is an argument
against treating "any working provider" as interchangeable.

Measured 2026-09-09 at `max_tokens=16384`, same authoring prompt:

| model | content | reasoning | completion tokens | valid JSON |
|---|---|---|---|---|
| `kimi-k3` | 3878 | 17,289 | 5,951 | yes |
| `kimi-k2.6` | 1994 | 20,070 | 6,024 | yes |

Both fit the 16384 floor, and Kimi shows the same cheap-reasons-more pattern as
DeepSeek.

## Why the factory was dead for 20 days

It was **not** undetected. It was deliberately parked, and the decision had no
expiry.

The chain, reconstructed from the promotions table and git history:

1. **2026-08-18/19** — a DeepSeek attempt failed on response shape
   (`deepseek-v4-pro` answered in `reasoning_content`; `deepseek-v4-flash` hit
   `strip_cot`'s unterminated-marker branch). Reverted to anthropic in
   `f62a2c1`.
2. That commit recorded the reasoning verbatim, and it was a defensible call at
   the time:

   > Left on anthropic deliberately even though that account is at its spend
   > limit until 2026-09-01: a blocked account produces no output and no spend,
   > whereas the DeepSeek path billed input tokens on all six briefs every hour
   > and produced nothing. Idle beats burning.

3. **2026-08-20 03:08:01** — last promotion written. The daily counts fall off a
   cliff: 143 on 08-19, 13 on 08-20, then zero for 20 days.
4. **2026-09-01** — the stated expiry passed. Nothing was watching for it.
5. **2026-09-09** — the account state had moved on from "spend limit until
   09-01" to "credit balance too low", which needs a purchase rather than
   patience.

### What actually went wrong

Three things, and the cadence was none of them:

- **A time-boxed decision was recorded only in prose.** "until 2026-09-01" in a
  YAML comment is not a timer, an issue, or an alarm. Nothing could act on it.
- **The fix-forward work was a TODO in a manifest comment.** That same block
  said: "To finish the switch: capture raw DeepSeek responses, handle
  `reasoning_content`, and check the CoT strip against them." That is exactly
  the work done on 2026-09-09 — it sat undone for 20 days because nothing
  tracked it.
- **The signal existed and nothing consumed it.**
  `factory_briefs_total{outcome="error"}` was counting correctly — roughly 2,880
  errors over the outage — and every cycle logged
  `CycleStats { approved: 0, ..., error: 6 }`. But there is **no scraper**: zero
  `prometheus.io/scrape` annotations, no Prometheus, no ServiceMonitor, no
  alerting rules in `deploy/`. A Grafana pod exists in `default` with nothing
  feeding it. `/healthz` deliberately does not reflect factory state, so the pod
  stayed 1/1 throughout — which is correct (a dead factory must not crash the
  service) but leaves the counter as the only signal.

So the only way to notice was for a human to go and look, and the reason to look
had been explicitly written down as "expected, revisit after 09-01."

### The fix, BUILT 2026-09-09

`agent-runner` now tracks factory staleness and answers on
`GET /factory/health`:

```
{"stale":false,"seconds_since_productive":29,"stale_after_secs":172800,"produced_this_process":false}
```

**200 when fresh, 503 when stale**, so the check is one command and needs no
Prometheus, no ServiceMonitor and no alertmanager:

```sh
kubectl -n trading get --raw \
  '/api/v1/namespaces/trading/services/agent-runner:8080/proxy/factory/health'
```

That returns a non-zero exit on 503, so it composes into cron or CI directly.
(Note: NOT `kubectl exec ... wget` — the runtime image has no `wget`.)

Definitions that matter:

- **Productive means a promotion was WRITTEN** — `approved + rejected > 0`. A
  rejected spec is a healthy factory: the pipeline ran and the gate said no.
  `error`, `skipped` and `dry_run` are explicitly NOT productive, because the
  outage was `error: 6` every cycle and that is precisely what must trip it.
- **A fresh process is healthy for one grace window.** With no promotion yet
  this process, age is measured from process start, so a just-booted pod does
  not alarm instantly — and a pod that never produces still alarms once the
  window passes.
- **Threshold defaults to 2× the schedule interval** (48h on the daily
  cadence), floored at 900s so a short test interval cannot make a hair-trigger.
  Override with `FACTORY_STALE_AFTER_SECS`.
- **Edge-triggered logging**: one ERROR entering stale, one INFO on recovery —
  not a line every cycle forever.
- Gauges `factory_stale` and `factory_seconds_since_last_promotion` are emitted
  too, for whenever a scraper does exist.

**Deliberately NOT wired to readiness.** An unready pod fails
`kubectl rollout status`, which would turn a dead factory into a failed deploy —
the same class of mistake as arming reconcile without credentials. A dead
factory must never take the deployment down with it.

Secondary, and nearly free: set `LLM_PRICE_*`. They are unset, so the router
meters every call at zero and `llm_cost_micros_total` is all `0` — the platform
cannot cost its own loop.

## Cadence: daily, not hourly

Changed 2026-09-09 to `FACTORY_SCHEDULE_INTERVAL_SECS=86400`. Hourly bought
almost nothing, measured:

- **The inputs barely move.** The backtest window is 1095 days, so an hour
  changes ~0.004% of it. Briefs and prompts are static files.
- **The output was near-duplicate.** Across the last 20 versions of
  `btc-1h-mean-reversion`, 17 were `zscore_reversion` on 1h with `vol_target`
  sizing, differing only in stop/target jitter and whether a time stop appeared.
  The schedule file already predicts this: a brief that dictates the thesis
  "leaves the model only the parameters". On a dictated brief the factory is a
  parameter jitterer, and running it more often produces parameter noise.
- **The output is not consumed.** 841 specs authored, 841 promotions, **4
  activations ever**. `btc-1h-mean-reversion` is at v151 running v96;
  `soxs-intraday-mean-reversion` is at v149 running **v3**; three of the six
  briefs have never been activated at all.
- **It is not free.** One cycle is ~179k tokens (61,659 in / 117,466 out) —
  ~2.3M/day, ~68M/month at the old cadence.

Note the scheduler awaits a full cycle THEN sleeps the interval, so this is a
gap between cycles, not a period, and cycles can never overlap.

## Choosing a provider (and what it costs)

`LLM_PROVIDER` in the overlay is the operator's choice and the only thing that
selects a vendor — there is no automatic failover yet. The manifest states the
approved value and nothing else; the reasoning lives here.

**Approved: `kimi`, 2026-09-09.**

### The three-way comparison behind that

Same open BTC-USD.X brief ("pick the style yourself"), each provider on its own
FRESH lineage so none authored against another's rejection reasons. Identical
pipeline, gate and backtest config (1095-day lookback, 25bps fee, 5bps
slippage, 100k capital).

| | anthropic (opus-4-5) | deepseek (v4-pro) | kimi (k3) |
|---|---|---|---|
| Wall clock | ~100s | ~480s | ~580s |
| Style chosen | sma_cross trend | sma_cross trend | sma_cross trend |
| Signal | 12/48 on 1h | 5/20 on 1d | 72/336 on 1h |
| Gate verdict | **Fail** (SharpeBelowMin) | Pass | Pass |
| Sharpe | -1.024 | 0.012 | 0.298 |
| Return | -8.78% | +0.02% | +2.83% |
| Notes written | 680 chars | **0** | 1957 chars |

**n=1 per provider — the backtest columns are single draws and are NOT a
ranking of model quality.** All three independently rejected mean-reversion for
BTC, which is the strongest signal in the run and says more about the evidence
than about any model.

The durable reason to prefer kimi is the last row. `PromotionReport` persists
only spec/backtest/gate; the analyst thesis, the debate and the critic's
verdict are all discarded. `notes` is therefore the ONLY lasting record of why
a spec looks the way it does, and **DeepSeek wrote none at all** — a
DeepSeek-authored spec is unexplainable after the fact.

### Two costs, accepted knowingly

1. **Kimi is forced to temperature 1** (it 400s on anything else; see
   `Vendor::temperature_override`), while every stage requests `Decimal::ZERO`.
   Kimi is the one provider that does NOT get the determinism the pipeline
   asks for, so its output varies more run-to-run.
2. **It is the slowest**: ~580s/brief against ~480s (deepseek) and ~100s
   (anthropic). The scheduler awaits a full cycle THEN sleeps
   `FACTORY_SCHEDULE_INTERVAL_SECS`, so cycles never overlap — this costs cycle
   FREQUENCY (~12/day vs ~20 on anthropic), not correctness.

### Token floors are sized for reasoning models

`max_tokens` caps reasoning and answer TOGETHER, and reasoning is billed as
output. The defaults (1024 frontier / 256 cheap) are sized for non-reasoning
models and starve these; at the old 2048 architect budget every brief died as
`ReasoningOnly` — 6/6 errors at 16:22 on 2026-09-09. Measured live with a real
spec-authoring prompt:

| model | budget | content | reasoning | finish |
|---|---|---|---|---|
| deepseek-v4-pro | 8192 | 2791 | 12,615 | stop |
| deepseek-v4-flash | 8192 | **0** | 30,798 | **length** |
| deepseek-v4-pro | 16384 | 3056 | 13,606 | stop |
| deepseek-v4-flash | 16384 | 5619 | 30,484 | stop |
| kimi-k3 | 16384 | 3878 | 17,289 | stop |
| kimi-k2.6 | 16384 | 1994 | 20,070 | stop |

**Counter-intuitive and worth keeping: the CHEAP model reasons more than twice
as hard as the frontier one**, so the cheap tier needs the LARGER budget, not a
smaller one. Both vendors show it. Floors are 16384/16384; they are floors, not
fixed sizes, and cost follows actual completion tokens.

### Why we left anthropic originally

Kept because it is the reason this spec exists: that account ran out of credit
and every brief failed with "Your credit balance is too low to access the
Anthropic API" from at least 01:48 on 2026-09-09 — 15 consecutive cycles, 6
errors each, zero specs authored, and **20 days unnoticed**. Resolved the same
day; both `claude-opus-4-5` and `claude-haiku-4-5` re-confirmed HTTP 200.
Anthropic is available again and is no longer the constraint on the provider
line.

### The 2026-08-19 DeepSeek reversion, explained

A DeepSeek attempt was reverted that day: `deepseek-v4-pro` returned "empty
response after processing" (the provider read only `choice.message.content`
while reasoning models answer in `reasoning_content`), and `deepseek-v4-flash`
produced "lenient parse failed: EOF while parsing a string at line 1 column
194" — truncated JSON well inside `max_tokens`, matching `strip_cot`'s
unterminated-marker branch exactly. Both causes are handled now (`ReasoningOnly`
and `llm_cot_unterminated_total` respectively), which is why that reversion did
not repeat.

## The part that is NOT built: the failover chain

### Config surface

`LLM_PROVIDER` becomes an ordered, comma-separated list; a single value keeps
today's meaning exactly, so this is backward compatible.

```
LLM_PROVIDER=anthropic,deepseek,kimi
```

### Gate semantics — the part to get right

Each member is armed **independently and strictly**, exactly as a single
provider is today:

- `LLM_LIVE_ENABLED=true` is still required for the list to contain any real
  vendor.
- Every named vendor must supply its own key. A named-but-unkeyed vendor is a
  **boot error**, never a silent skip and never a silent downgrade to mock.
  This is the rule most likely to be quietly weakened during implementation:
  "skip the ones without keys" turns a typo into a chain of length one, and the
  operator would never know their failover was disarmed.
- Duplicates and unknown tokens stay `Misconfig`.
- `mock` may not be mixed with real vendors — a mock in the chain would silently
  answer with fixture text after a real provider failed.

`ResolvedProvider::OpenAiCompat { vendor, api_key }` already generalises the
compat vendors, so the chain is `Vec<ResolvedProvider>` and the constructed form
is a `Chain(Vec<AnyProvider>)` that itself implements `Provider`.

### Insertion point — why this is cheap

Every pipeline stage is generic over `P: Provider` and takes `&Router<P, S>`;
`Router` holds its provider by value. A `Chain` that implements `Provider` slots
straight in. **All 8 stage files are untouched.** The change is
`router_boot.rs` plus two concrete type annotations in `main.rs`.

### Error classification

| Error | Fail over? | Why |
|---|---|---|
| `Status(401/403)` | yes | auth/credit — the exact failure of 2026-09-09 |
| `Status(400)` carrying a billing message | yes | Anthropic reports "credit balance too low" as 400 |
| `Status(5xx)`, `Http(_)` | yes | vendor-side or transport |
| `Throttled` | retry first, then fail over | today's backoff still applies per member |
| `ReasoningOnly` | yes | another vendor may not be a reasoning model |
| `Parse`, `EmptyResponse` | **no** | the response arrived; the prompt or budget is at fault, and retrying elsewhere doubles spend on a broken prompt |
| `Misconfig` | no | boot error, never reached at call time |

Generic `Status(400)` is the ambiguous one: it is both "your bill is unpaid" and
"your request is malformed". Failing over on it costs one wasted call on the next
provider; not failing over on it reproduces exactly the outage this document
exists for. **Fail over, and let the metric show how often it was the wrong
call.**

### Observability — a required part of the work, not a follow-up

Failover that never fires proves nothing. The re-ask fired **zero** times in ~425
live architect calls, so its absence was not evidence it worked; it was only
proven by deliberately breaking a prompt. The same trap applies here.

- `llm_provider_attempt_total{provider,label,outcome}` — every attempt.
- `llm_provider_failover_total{from,to,reason}` — every handover.
- A WARN naming `from`, `to`, and the classified reason.
- **Proof obligation:** the chain is not done until a fault-injected run has been
  observed failing over — point the primary's base URL at a dead host, or use a
  deliberately invalid key, and watch the cycle complete on the secondary. A
  green test suite is not evidence.

### Provenance — record which model authored a spec

`strategy_promotions.report` holds `{backtest, recomputed, spec_id, stated,
verdict, version, violations}` and **no model or provider**. Today you cannot
tell what wrote any stored strategy. Once a chain exists, a Claude-authored and a
Kimi-authored spec become indistinguishable in the record, and "the factory got
worse this week" becomes unanswerable.

Add `report.authored_by = { provider, model, failed_over: bool }`. This is the
same concern F-14 closed for account P&L, applied to strategy authorship.

## Why not adopt a framework

The ask was to eliminate hand-rolled code with an open-source Rust routing
framework. Surveyed 2026-09-09 against crates.io and GitHub.

**No Rust library ships provider routing.** Not one has fallback chains, load
balancing, or cost/latency routing. `genai` says so in its own source ("Retry
policy stays with the caller"); `rig`'s only retry is SSE reconnect backoff.
**TensorZero, the Rust LiteLLM analogue (11.7k stars), was archived 2026-06-11.**
LiteLLM itself is a Python service, which CLAUDE.md forbids — and a gateway's
value is multiplexing many callers, while this platform has exactly **one** LLM
caller by architectural rule.

| Crate | Version | Last release | 90-day downloads |
|---|---|---|---|
| `async-openai` | 0.42.0 | 2026-09-09 | 2,459,837 |
| `rig-core` | 0.42.0 | 2026-08-17 | 1,488,780 |
| `genai` | 0.6.5 (0.7.0-beta.23) | 2026-09-08 | 133,976 |
| `langchain-rust` | 4.6.0 | 2024-10-06 | 12,102 |
| `llm-chain` | 0.13.0 | 2023-11-15 | 6,611 |
| `swiftide` | 0.32.1 | 2025-11-15 | 1,903 |
| `allms` | 0.43.0 | 2026-09-06 | 743 |

More importantly, the plumbing is not what this crate mostly is. Of 1,948 lines,
the two provider impls were **538 (~28%)**. The rest is the arming gate (384),
`rust_decimal` cost metering, CoT stripping, the `MockProvider` determinism seam
that lets the whole factory be tested with zero spend, and the CI boundary test
that only `agent-runner` may import `llm`. No framework provides those in the
shape this repo needs, so adopting one means wrapping it anyway — relocating
custom code rather than deleting it, and deleting the part that already works.

Three further frictions: money here is `Decimal` (even `temperature`), while
frameworks report usage as f64; the platform needs **no tools, no streaming, no
structured output, no RAG**, which is exactly what frameworks sell; and the
workspace pins `reqwest` with `default-features = false, rustls-tls` against
rustls/ring, where `common::telemetry::init` already carries a multiple-crypto-
provider workaround a default-feature framework would risk re-tripping.

`rig-core` remains the right candidate **if and when tool-using agents are
actually wanted** — it is the only crate with both DeepSeek and Moonshot as
first-class providers. It is not a way to delete this crate. Budget for its
cadence: 32, 17 and 31 breaking changes in v0.42, v0.41 and v0.40.

## Non-goals

- Cost- or latency-based routing. Ordered failover only.
- Replacing the analyst/debate/architect/risk-critic stages with a framework's
  agent abstraction. They are fixed prompt stages with domain validators, not
  tool-using agents, and moving them would put LLM logic nearer the order path
  for no functional gain.
- Bedrock and Gemini. Still dormant config entries.

## Effort

≈ 3–4 days, 400–600 LOC, no new dependencies, 8 stage files untouched. The work
is concentrated in gate semantics and error classification, not plumbing.
