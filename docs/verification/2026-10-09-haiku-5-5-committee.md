# The idea committee on Claude Haiku 5.5: the paper host's premarket run

**Date:** 2026-10-09, 12:31–12:35Z (08:31–08:35 ET, a Friday)
**Host:** `capybara-paper` (devbox overlay), agent-runner image `e09b3fc`
**Evidence:** the `devbox-diagnostics` run 37937181164
(`service=agent-runner`, `tail=500`), dispatched from `devbox/web-ui-redesign`
at 13:29Z. No order path was involved. The committee proposes ideas; it places
nothing.

## Why

The cheap Anthropic tier moved to `claude-haiku-5-5` on 2026-10-08 (PLAN.md,
"Claude Haiku 5.5 on the cheap tier"). The live check that change left open
was the committee's next premarket run on the paper host.

## What the logs show

agent-runner booted at 03:59Z with the idea worker on Anthropic, live, at
$2 a run:

```
"idea worker: llm provider resolved","mode":"anthropic (live)","cap_usd":"2"
```

Its first run of the day claimed `PCRX` at 12:31:11Z with $5 of the day
remaining. Both tiers answered. Each learned on its first call that the model
refuses `temperature`, then carried on:

```
12:31:11.367Z "anthropic: model rejects temperature; omitting it from now on","model":"claude-haiku-5-5"
12:31:32.656Z "anthropic: model rejects temperature; omitting it from now on","model":"claude-opus-5-5"
```

Five ideas were claimed and reported in a row:

| Run | Symbol | Cost (USD) | Committee outcome |
|---|---|---|---|
| 46 | PCRX | 0.0675706 | rejected |
| 47 | SAIQ | 0.0717668 | rejected |
| 48 | CMG | 0.0658604 | rejected |
| 49 | AAOI | 0.0706359 | rejected |
| 50 | SDEV | 0.0691211 | rejected |

Each `result reported` line carries `produced_idea: false` and core-api's status
`"rejected"`. That is the committee's own no-trade decision, reported as a
result. It is not a failure: a failed run reports through the worker's fail
path and logs `failed`, and no such line appears. The day's remaining budget
fell by exactly each run's cost: $5 → $4.9324294 → $4.8606626 → $4.7948022 →
$4.7241663.

## Against the B6 baseline

B6's one live run (2026-10-02, `claude-haiku-4-5` on the cheap tier) cost
$0.074169. These five cost $0.0659–$0.0718 each, $0.3449548 in all. That is
close to B6's figure, as expected: the frontier calls dominate a run's cost,
and the frontier model is the same.

## What this shows

- **Haiku 5.5 runs live on the cheap tier** on the paper host, alongside Opus
  5.5 on the frontier tier, through `temperature`'s removal on both.
- **No run failed.** The tail holds no fail, refusal or `TokensExhausted`
  line, and every claimed idea was reported.
- **The run total did not move.** Each run cost within 11% of B6's single run.

## Not shown here

- **The per-turn split:** the cheap turns' share of each run, expected near a
  tenth of B6's ~$0.009, and whether any turn was flagged "stopped at its
  token limit". The worker's log carries the run's total, not its turns. Each
  run's turns, with model and tokens, are on the idea's Runs view (`/ideas`),
  which this session cannot reach.
- **Why each idea was rejected.** The research manager's reasons are in the
  idea records, not the logs.
