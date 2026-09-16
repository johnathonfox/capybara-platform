# A factory spec must trade the briefed instrument (#100)

**Date:** 2026-09-16 · **Issue:** #100 · **Scope:** `services/agent-runner` (architect stage), `crates/contracts` (`AnySpec::universe`)

## Defect, verified on main (62e0b84)

Nothing compared the spec's `universe` with `brief.instrument_id`. The prompt
states the instrument, but the architect parse accepted any spec that passed
the strict schema. A SOXS brief answered with a SOXL spec went through as
follows:

- It was filed under the SOXS lineage, because `run_pipeline` overwrites `id`
  from the brief.
- The factory backtested it over SOXS bars (`schedule::run` fetches by the
  brief's instrument) and stored that as `claimed_backtest`.
- core-api re-ran it over SOXL bars.
- The lineage's rejection feedback then described another instrument.
- `long_only` is checked per brief, so it never covered the swapped instrument.

## Fix

The strict parse now includes `check_universe`. The spec must have a static
universe with `symbols == [brief.instrument_id]`. Anything else is an
`InvalidSpec`, which uses the existing single bounded re-ask. The hint names
the instrument the brief requires and what the spec traded instead. A wider
universe is refused too, since the factory backtester cannot run one anyway.

The check runs before the `long_only` side check, so a short spec on the wrong
instrument is refused for its instrument first.

`AnySpec::universe()` was added to `contracts`, and `is_us_equity` now uses it.

## Evidence

The new tests in `pipeline::stages::architect::tests` use a spec derived from
the published v0.2 example, so it is known to parse:

| Test | Scenario | Expect |
|---|---|---|
| `a_spec_for_another_instrument_is_refused` | SOXS brief, SOXL spec on both attempts | `InvalidSpec` naming both instruments |
| `a_universe_wider_than_the_briefed_instrument_is_refused` | SOXS brief, `[SOXS, SOXL]` spec | `InvalidSpec` |
| `a_wrong_instrument_is_re_asked_and_the_corrected_spec_is_accepted` | SOXL, then SOXS | accepted after exactly one re-ask, whose hint names `SOXS.US` |

Before the fix, all three failed: the mismatched spec was accepted.

```
test pipeline::stages::architect::tests::a_spec_for_another_instrument_is_refused ... FAILED
test pipeline::stages::architect::tests::a_wrong_instrument_is_re_asked_and_the_corrected_spec_is_accepted ... FAILED
test pipeline::stages::architect::tests::a_universe_wider_than_the_briefed_instrument_is_refused ... FAILED
```

After the fix they pass, and `cargo test -p agent-runner` shows 127 passed.

Enabling the check broke **17 existing tests**. Each had been passing while
briefing one instrument and feeding a spec for another, which is the defect
itself:

- a BTC brief with a `[BTC, ETH]` fixture;
- SOXS lineage tests on a BTC spec;
- a SOXL long-only test on a SPY short spec;
- an ETH prompt test on a BTC spec;
- a schedule test that briefed MSFT and GOOG with an AAPL spec.

Each fixture now trades the briefed instrument. The long-only tests now use a
short spec on SOXL, so they still prove refusal by side rather than by
instrument.

## Not measured

Production data was not queried to see how often this happened: k3d and the
devbox were off limits for this run. Nothing was deployed; the redeploy hold is
in effect.
