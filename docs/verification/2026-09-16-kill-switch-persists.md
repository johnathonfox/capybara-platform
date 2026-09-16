# The kill switch survives a restart (#86)

**Live on k3d, 2026-09-16 14:07–14:21 ET.** core-api and bot-runtime built from
a local merge of this branch with #126 (the combination that will run once both
merge): `capybara_core-api:combo8486-1789581906@sha256:3153cd09…` and
`capybara_bot-runtime:combo8486-1789581906@sha256:c5bec10f…`. Broker equity
$32,102.75 throughout (account flat).

| Step | Evidence |
|---|---|
| core-api rolled | migration `0018` ran; `strategy_risk_state` exists, 0 rows |
| Bots rolled to the new image | all four runners warmed; first SOXS 5m bucket closed |
| **Peak persisted** | row `soxs-intraday-mean-reversion`, version 3, `peak_equity 32102.75` (= broker equity), `halted_at_ns` null, written 18:11:03Z |
| **Restart resumes it** | `rollout restart` of the SOXS runner at 14:14:35 ET; the new process evaluated 2 buckets (`bot_timeframe_bars_total 2`, no `bot_risk_state_read_errors_total`) and the row's `updated_at` stayed `1789582263` |

The last row is the property. A process that started fresh — the defect — has
no known peak, so it reports the current equity on its first bar and moves
`updated_at` (the `GREATEST` upsert keeps the value but touches the row). An
unchanged `updated_at` with bars evaluated means the process read the stored
peak before deciding.

## Not staged live

A halt was not triggered: it needs a real kill-switch breach, or a planted halt
row that would then need a database delete to undo. The halt path (resume
halted, record once, retry on failure) is covered by the driver and store tests,
each mutation-checked.
