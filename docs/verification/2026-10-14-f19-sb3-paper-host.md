# `F-19` and `SB-3` on the paper host

**Date:** 2026-10-14, 17:08–17:12 ET.
**Host:** `capybara-paper` (devbox overlay).
**Build:** `1a8501b` (core-api and agent-runner), deployed 21:08:38Z through
`devbox/web-ui-redesign` (CI run
[38636776031](https://github.com/johnathonfox/capybara-platform/actions/runs/38636776031)).
**Driver:** this session. F-19 ran through the `paper-run` job's scenario
`f19-drift`, as the service principal; it sends no order. SB-3 was read from
agent-runner's log through `devbox-diagnostics`.

## `F-19`: a reserved id is refused

Run [38638286551](https://github.com/johnathonfox/capybara-platform/actions/runs/38638286551):

| Call | Answer |
|---|---|
| `GET /strategies/drift` | 200 `{"drifted":[],"stale_after_secs":180}`: the route still answers |
| `POST /strategies`, the `btc-reversion-v1` example spec with `"id":"drift"` | **422** `reserved_id: strategy id "drift" is a route under /strategies/, so GET /strategies/drift would never read it; choose another id` |
| `GET /strategies?status=candidate` | 200 `[]`: nothing was stored |

The service principal can register (`register` is behind the registry-writer
guard, which admits it). So this is the path that agent-runner's promote client
takes. Before the fix, the same body was answered 201 and stored. The
Postgres-gated test shows that: with the refusal removed it gets 201 and the row
exists.

## `SB-3`: each worker names its own models

Run [38638286429](https://github.com/johnathonfox/capybara-platform/actions/runs/38638286429),
agent-runner image `1a8501b`, booted 21:08:34Z:

```
agent-runner: llm provider resolved  mode=mock
idea worker:  llm provider resolved  mode="anthropic (live)" frontier=claude-opus-5-5 cheap=claude-haiku-5-5 cap_usd=2
brief worker: llm provider resolved  mode="anthropic (live)" frontier=claude-opus-5-5 cheap=claude-haiku-5-5 cap_usd=2
```

The devbox overlay sets no `BRIEF_` or `IDEA_ANTHROPIC_MODEL_*` keys. Both
workers therefore fall back to the shared `ANTHROPIC_MODEL_*` pair, as before
the change, and the shared factory router stays on mock. That a scoped key
overrides the shared one is shown by the `gate` units. This host was not
reconfigured to show it live, because nobody has asked for different models.

Account flat throughout: 0 positions, 0 open orders.
