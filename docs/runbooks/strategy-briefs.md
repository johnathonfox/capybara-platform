# Strategy briefs: asking the agents for a strategy

DECISIONS 22. An admin writes a **brief** on `/factory` ("New strategy"): a
registry instrument, an objective in plain words, long only or not, and
optionally a lineage name. agent-runner's **brief worker** authors a strategy
spec for it with the factory pipeline (analyst → debate → architect → risk
critic). It registers the spec and submits its promotion exactly as the
scheduled factory does, and core-api's promotion gate recomputes and
backtests it and records approve or reject.

What a brief never does:
- **Trade.** An approved version is a registry verdict, not a deployment. It
  runs only after an admin activates it on its page (`/factory/:id`), the
  same step as for any other strategy.
- **Decide.** The brief shows core-api's own promotion record for the version.
  The worker's local verdict is stored for comparison only.
- **Author twice.** Once a run has registered a version, the brief is never
  authored again, whatever happens to that run.

What it refuses: an instrument the registry reserves from the factory
(`factory: false` in `contracts/registry/instruments.yaml`; today SOXL.US and
SOXS.US, DECISIONS 33). The create returns 422 `factory_excluded` and the form
shows the same message before sending. SOXL is traded by the SOXL desk
(DECISIONS 28), and SOXS not at all.

What it does spend is **LLM money**.

| Limit | Where | devbox |
|---|---|---|
| Per run | agent-runner, `BRIEF_RUN_CAP_USD` (BudgetedProvider) | $2 |
| Per New York day | core-api, `BRIEF_DAILY_COST_CAP_USD`: a claim is refused when the day's spend, plus every in-flight run's cap, plus this run's cap would pass it | $6 |
| Briefs per day | core-api, `BRIEF_DAILY_MAX` (cancelled ones count) | 6 |
| Open at once | core-api, `BRIEF_MAX_OPEN` | 2 |

With the idea committee's $5, the paper host's LLM ceiling is $11 a New York
day.

## Where it runs

- `BRIEF_WORKER_ENABLED=false` in `deploy/k8s/base`. The **devbox** overlay
  (`capybara-paper`) arms it (operator decision 2026-10-09).
  `scripts/check_overlay_policy.py` fails if any other overlay does, and if
  the armed one lacks `AGENT_SUBMIT_ENABLED=true`, the caps or the
  `BRIEF_LLM_PRICE_*` prices.
- The worker reads its own scoped LLM settings (`BRIEF_LLM_PROVIDER`,
  `BRIEF_LLM_LIVE_ENABLED`, `BRIEF_LLM_PRICE_*`, `BRIEF_LLM_TOKEN_FLOOR_*`).
  The scheduled factory in the same agent-runner reads the shared `LLM_*`
  keys, live on Anthropic on the paper host since 2026-10-17 (one uncapped
  daily cycle, about $0.30); the idea committee keeps `IDEA_LLM_*`.
- Its models are scoped the same way (BACKLOG `SB-3`):
  `BRIEF_ANTHROPIC_MODEL_FRONTIER` / `_CHEAP` before the shared
  `ANTHROPIC_MODEL_*`, which the committee also reads. Change
  `BRIEF_LLM_PRICE_*` with them. The boot line "brief worker: llm provider
  resolved" names the two models in use.
- It needs `ANTHROPIC_API_KEY` and `BOT_SERVICE_TOKEN` in the host's
  `trading-secrets`. The deploy job's credentials step refuses to deploy an
  armed worker without them.
- It refuses to start (reported as stopped, `registry_submit_disarmed`)
  when `AGENT_SUBMIT_ENABLED` is off: a run would spend and register
  nothing.

## A brief's life

1. **Queued.** core-api checks the brief (registry instrument, objective
   length, lineage name), fixes its lineage id, and queues it. Asking again
   for an open brief returns that brief instead of a second one.
2. **Authoring.** The worker claims it under a lease (`BRIEF_LEASE_SECS`,
   600s) and keeps it with a heartbeat every 60s. Before any model call it
   reads the gate's own bar window: too little stored history fails the run
   at **$0** (`insufficient_history`).
3. **Verifying.** The spec is registered as version N of the lineage and
   core-api is told at once. core-api's gate backtests it, which takes up to
   `PROMOTION_BACKTEST_BUDGET_MS`.
4. **Done.** The list shows core-api's verdict for vN: approved (not running
   until activated) or rejected with its violations.

A run that fails before registering is retried once (`BRIEF_MAX_ATTEMPTS`,
2) when the failure could end differently: rate limits, an unreadable model
answer, a spec that did not validate. A run stopped at its own cap, a
model's refusal or a misconfiguration is not retried. A queued brief nobody
claims expires after `BRIEF_QUEUED_MAX_AGE_HOURS` (24).

A worker that stops reporting is resolved by core-api's sweep when its lease
lapses. The run is counted at its cap until it reports, and its real cost
replaces that estimate if it ever does. If it registered a version, the
brief closes on that version's verdict or fails; it is never re-queued.

## Watching

- `/factory` → **New strategy** shows:
  - the worker line: ready, authoring, judging, paused for budget, or stopped;
  - today's spend, what is held for runs in progress, and the limits;
  - every brief, with core-api's verdict and a link to the strategy.

  **Runs** expands each run's cost, tokens, models, error and the agents'
  turns.
- `GET /briefs/worker` (through core-api) is the worker's own report.
- Logs: `devbox-diagnostics` with `service=agent-runner` (`brief worker:`
  lines) and `service=core-api` (`strategy brief` lines).

## Crypto briefs

The gate needs stored history in its window. The paper host does not stream
crypto, so the `gap-stats` CronJob's backfill also loads every registry
crypto pair (`backfill --crypto`, nightly, resuming). Until its first run
completes, a crypto brief fails at $0 with `insufficient_history`.

Judging is not running. An approved crypto version, once activated, needs
live crypto bars on the host to trade; the paper host does not stream them
(`ALPACA_CRYPTO_ENABLED=false`), so such a bot would sit idle. Check the
dashboard's Vendor feeds card before activating one; the form says so when a
crypto instrument is chosen.

## Stopping

Set `BRIEF_WORKER_ENABLED=false` in the devbox overlay and deploy. Queued
briefs then wait and expire; the form says authoring is not running. To stop
one brief, cancel it while it is queued. A brief being authored finishes
within its run cap.
