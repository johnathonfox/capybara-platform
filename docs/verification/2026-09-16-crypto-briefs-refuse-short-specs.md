# Crypto briefs refuse short specs (#101)

**Date:** 2026-09-16 · **Issue:** #101 · **Scope:** `services/agent-runner/src/pipeline/{brief,run}.rs`

## Defect, verified on main (62e0b84)

The only shortability guard in the factory was the opt-in `long_only` brief
flag, checked in the architect stage. The `BTC-USD.X` and `ETH-USD.X` briefs in
`factory_schedule.yaml` do not set it. Nothing downstream checks `side`
against shortability: `grep SpecSide` over core-api's strategy registry, the
promotion crate, the backtester and spec-engine finds only interpretation, no
gate.

A short crypto spec therefore backtested, could pass the gate, and after
activation had every entry refused at the pre-trade gate.

**The broker fact, read-only against paper on 2026-09-16 (`GET /v2/assets/{symbol}`):**

| Symbol | Class | Shortable |
|---|---|---|
| BTC/USD | crypto | false |
| ETH/USD | crypto | false |
| SOXL | us_equity | false |
| SOXS | us_equity | false |
| MSFT | us_equity | true |

## Fix

A new method, `StrategyBrief::refuses_short()`, returns true when either:

- the brief sets `long_only`, or
- the instrument registry's `asset_class` is `crypto`.

Both architect calls in `run_pipeline` (first draft and revisions) now pass it
instead of `brief.long_only`, so the refusal uses the existing re-ask.

Equity shortability is per asset and changes at the broker. agent-runner must
not call vendor APIs, so equity shortability is not derived; an unshortable
equity still sets `long_only`, as SOXL does. An instrument missing from the
registry derives nothing; the schedule loader already warns about those.

## Evidence

The new test `pipeline::run::tests::a_short_spec_on_crypto_is_refused_without_a_long_only_flag`
uses a BTC-USD.X brief with `long_only: false`. The architect returns a short
spec built from the published v0.2 crypto example, with `side` set to short and
the symbol set to BTC-USD.X.

- **Before:** `unwrap_err()` found `Ok(Candidate { ... side: Short ... gate.verdict: Pass })`. The short crypto spec came out of the pipeline as a passing candidate.
- **After:** `PipelineError::InvalidSpec` is returned after the single re-ask.

`brief::tests::crypto_refuses_short_from_the_registry_and_equities_only_by_flag`
pins the derivation:

| Brief | `long_only` | Refuses short? |
|---|---|---|
| BTC | not set | yes |
| ETH | not set | yes |
| SOXS | not set | no |
| SOXL | set | yes |
| instrument not in registry | not set | no |

`cargo test -p agent-runner` shows 126 passed.

## Found, not changed

**SOXS.US is `shortable: false` at the broker today, and neither SOXS brief
sets `long_only`.** Both SOXS briefs can still author short specs that can never
trade. Setting the flag changes what those lineages may author, so that is left
to the operator.

Nothing was deployed; the redeploy hold is in effect.
