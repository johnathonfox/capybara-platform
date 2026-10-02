# B6 idea committee: one capped live run

Run 2026-10-02 03:53–03:58 UTC. The operator approved the spend in chat
beforehand: one run, frontier `claude-opus-5-5` ($4 / $20 per MTok),
cheap `claude-haiku-4-5` ($1 / $5), hard-capped at $2 per run by
`BudgetedProvider`. The idea was CTVA from the B4 live scan of 2026-10-01
(`2026-10-02-b4-idea-scout-live-scan.md`). The other four ideas from that scan
were set to `dismissed` in the throwaway database first, so the worker could
claim only this one. No credential was printed or logged.

**Result: PASS.** The worker claimed the idea, ran the committee to the
research manager's decision (no trade), and reported the run. core-api
recorded it (`idea_runs.outcome = rejected`, cost $0.074169, 9,760 tokens in,
3,130 out) and moved the idea to `rejected` with the manager's reason. Total
spend for the session, failed attempts included: **$0.083514** (the first
attempt spent $0.009345 on cheap calls before the defect below stopped it).
No order path was involved.

## What the committee concluded

The research manager's reason, as stored:

> The ~84% drop is the Vylor (VYLR) spin-off, not a collapse. RSI 5.8,
> Bollinger −2.13 and the gap are artifacts of the price reset. ATR of 6.79
> is distorted and can't be used for stops or sizing. …

That is the right call, and it came from the right place. The news analyst
read the spin-off out of the guardrail's paraphrase of the captured headlines.
The bull and bear both called the long and short cases weak. The trader and
risk manager were not reached, which is the designed early exit: no idea, no
spend on idea-writing.

One analyst error to note: the macro analyst called the 2s/10s curve
"inverted" while quoting 10Y 5.29% above 2Y 4.88%, which is not inverted.
That is the model misreading the numbers, not the code. Nothing in the gate
depends on it, but it is a reason the macro view is advisory text only.

## Defects found live, fixed in this PR

1. **Worker burned every attempt in milliseconds.** The first attempt failed
   (see 2), the worker reported it as retryable, re-claimed immediately and
   failed twice more within 50 ms. That used up core-api's 3 attempts and
   moved the idea to `failed`. Fix: `step` now returns `Stepped`, and after
   a failure the worker waits a poll before claiming again. (The idea was
   reset in the throwaway DB to retry.)
2. **`claude-opus-5-5` rejects `temperature`.** The API returned 400
   "`temperature` is deprecated for this model." on the first frontier call.
   Fix in `crates/llm/src/anthropic.rs`: on exactly that 400, the provider
   retries once without the field and remembers the model. No model list is
   hard-coded. Stub-server tests cover the retry, the memory, and that other
   400s are not retried.
3. The result log read `core_status` from the wrong key (it is under
   `idea.status`). Logging only; fixed.

## Environment note (sandbox only)

From this cloud session, a direct connection to `api.anthropic.com` fails
TLS for reqwest/rustls (`UnknownIssuer`): the sandbox re-signs that host and
rustls's built-in roots don't include the sandbox CA. Routing it through the
session proxy (dropping it from `NO_PROXY` for the one process) works. This is
a property of the session, not of the code. A normal host or the cluster needs
nothing.

## Not exercised live

The trader and risk-manager steps, and therefore core-api's gate on a real
model-written idea, were not reached: the manager declined. The mock-provider
suite covers them (`tests/ideas_committee.rs`: schema retry, risk reject and
adjust, invalid adjustment, run cap). A live idea-producing run needs another
spend approval.
