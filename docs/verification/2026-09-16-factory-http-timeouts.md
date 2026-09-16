# Factory HTTP calls are bounded (#102)

**Date:** 2026-09-16 · **Issue:** #102 · **Scope:** `crates/llm`, `services/agent-runner/src/promote/client.rs`

## Defect, verified on main (62e0b84)

`AnthropicProvider`, `OpenAiCompatProvider` (DeepSeek, Kimi) and
`HttpRegistryClient` each built a bare `reqwest::Client::new()`, which sets no
timeout. `factory::schedule::run` awaits briefs one after another, so a vendor
or core-api that accepts the connection and then never answers blocks that
cycle and every later one, with the pod still 1/1.

## Fix

| Client | Request bound | Connect bound |
|---|---|---|
| LLM providers | `LLM_HTTP_TIMEOUT_SECS`, default 600 | `LLM_HTTP_CONNECT_TIMEOUT_SECS`, default 10 |
| Registry (core-api) | `REGISTRY_HTTP_TIMEOUT_SECS`, default 600 | `REGISTRY_HTTP_CONNECT_TIMEOUT_SECS`, default 10 |

- **Why 600s for the LLM:** kimi-k3 took ~580s for a whole brief of several
  calls on 2026-09-09 (`docs/superpowers/specs/2026-09-09-llm-provider-failover.md`),
  so a single reasoning call needs minutes.
- **Why 600s for the registry:** `submit_promotion` waits for core-api's own
  backtest, which `PROMOTION_BACKTEST_BUDGET_MS` bounds at 240s. The comment on
  that budget said the caller had no timeout; it now says the budget must stay
  below the caller's.

A timeout surfaces as `LlmError::Http` / `RegistryError::Http`, which fails one
brief (counted as `error`); the schedule moves on. `prior_rejection_reasons`
stays non-fatal and returns empty.

## Evidence

Each test runs against a real TCP listener that accepts and never writes a
byte. The client is set to a 300ms timeout, and an outer 5s guard turns a hang
into a failure.

Before, with the clients still `Client::new()`:

```
test anthropic::tests::a_stalled_vendor_times_out_instead_of_hanging ... FAILED
complete() hung on a stalled vendor: no HTTP timeout: Elapsed(())
test openai_compat::tests::a_stalled_vendor_times_out_instead_of_hanging ... FAILED
test promote::client::tests::a_stalled_registry_times_out_instead_of_hanging ... FAILED
test result: FAILED. ... finished in 5.00s
```

After:

```
test anthropic::tests::a_stalled_vendor_times_out_instead_of_hanging ... ok
test openai_compat::tests::a_stalled_vendor_times_out_instead_of_hanging ... ok
test result: ok. 2 passed; ... finished in 0.30s
test promote::client::tests::a_stalled_registry_times_out_instead_of_hanging ... ok
test result: ok. 1 passed; ... finished in 0.60s
```

Each test asserts `reqwest::Error::is_timeout()`, not just "some error".

## Not deployed

Nothing was redeployed: redeploys to k3d and the devbox are on hold. The
defaults apply on the next deploy without any overlay change.

## Out of scope, noted

`bot-runtime` (`registry_client.rs`, `core_api_client.rs`), `mcp-server`
(`core_client.rs`) and `gateway` still build bare `reqwest::Client::new()`.
