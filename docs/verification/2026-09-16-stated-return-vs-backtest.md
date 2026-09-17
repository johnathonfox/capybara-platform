# A stated expected return is compared with the backtest (#103)

**Date:** 2026-09-16 · **Issue:** #103 · **Scope:** `crates/promotion`, `services/core-api` (backtest gate), `services/agent-runner` (promote + architect prompt), `tools/promote`

## Defect, verified on main (62e0b84)

Two places said a stated `expected_return_pct` was checked, and nothing checked it:

- The comment in `crates/promotion/src/check.rs::check_stated` said
  `tools/promote` compares it with the backtest's total return.
- `services/agent-runner/prompts/architect.md` told the model the same thing.

`grep expected_return` over `tools/promote` finds nothing, and
`BacktestThresholds` did not even carry the return. An architect stating +40%
for a spec that backtests at -20% raised no violation, and the claim was stored
unflagged in `report.stated`. That breaks the binding rule "never trust
model-stated numbers; flag stated ≠ recomputed".

## Fix

- **`crates/promotion`:**
  - `BacktestThresholds` gains `total_return_pct`.
  - `fold_backtest_gates` compares `report.stated.expected_return_pct` with it
    and raises `StatedNeqRecomputed { metric: ExpectedReturnPct }`.
  - The comparison uses the same `stated_tolerance` (0.01) and
    `enforce_stated_mismatch` switch as `risk_reward` and `max_loss_pct`. That
    is the design default in
    `docs/superpowers/specs/2026-07-18-strategy-registry-promotion-design.md`:
    stated ≠ recomputed is enforced.
  - All three promoters call this fold, so all three get the check.
- **`services/core-api` (the authoritative gate):**
  - `judge` now receives the submitter's `stated` claim.
  - The claim is threaded through `recompute_via_env` → `recompute` → `judge`.
    The handler passes `gate::stated_claims(&report)`, the same reader
    `gate_report_for` already used, now factored out.
  - The comparison is against the return **core-api measured**. Enforced
    violations are what core-api stores, so the flag lands in
    `report->'violations'`.
- **Architect prompt:** `expected_return_pct` is removed from the envelope
  template, and the model is told not to state it. The number it would be
  compared with is the gate's own backtest over its whole lookback, after
  friction, which the model cannot know. This follows the prompt's existing
  "a plausible-looking guess is worse than an omission".

## Behavior change to watch

**Before this change the template asked for `expected_return_pct`,** so
architects have likely been stating it. Once this code is live, any spec
that still carries the claim is rejected with
`StatedNeqRecomputed/ExpectedReturnPct`. That reason is fed back to the lineage,
so the next version should drop it.

Prompts deploy only via Tilt, and nothing is deployed now (redeploy hold). The
code and the prompt should ship together. Code without the prompt would reject
most factory specs until the prompt catches up.

## Evidence

**Before**, with the plumbing in place but no comparison:

```
test check::tests::a_stated_expected_return_the_backtest_contradicts_is_flagged_and_fails ... FAILED
test check::tests::the_stated_mismatch_switch_shadows_an_expected_return_mismatch ... FAILED
test check::tests::a_stated_expected_return_within_tolerance_is_not_flagged ... ok   (control)
test check::tests::an_omitted_expected_return_is_never_a_violation ... ok            (control)
test strategy_registry::backtest_gate::tests::a_stated_return_core_api_did_not_measure_fails_the_judgement ... FAILED
```

**After:** all pass.

| Crate | Tests passed |
|---|---|
| promotion | 44 |
| core-api lib | 588 |
| agent-runner | 124 |
| promote | 6 |

Clippy (`-D warnings`) and fmt are clean.

## Not exercised

The core-api handler was not run end to end against Postgres with marketdata
bars. The handler change is a single argument, and the judgement it feeds is
unit-tested. The Postgres-gated suites stay `#[ignore]`d in
`cargo test --workspace`.
