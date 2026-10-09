# S17 — the first strategy brief authored live on the paper host

**Date:** 2026-10-09 (03:35–03:50Z; 23:35–23:50 ET on 2026-10-08)
**Host:** `capybara-paper` (devbox overlay), images at `cd6dc55`
**Account:** the paper host's own Alpaca **paper** account. No order was
placed, cancelled or changed: the reconcile sweep saw `orders_seen: 0` on every
pass through the window below.
**Evidence:**
- the `deploy-devbox` job of CI run 37879342486;
- `devbox-diagnostics` runs 37880223046 and 37881084447 (`service=agent-runner`);
- `devbox-diagnostics` runs 37880225261 and 37881111285 (`service=core-api`);
- all dispatched from `devbox/web-ui-redesign`;
- the operator's screenshot of `/factory` while the run was authoring.

## Why

The operator found no way to create a strategy and chose **brief → agents**,
with live LLM spend on the paper host under per-run and daily caps
(DECISIONS 22). This record covers the first brief run end to end on that
host.

## The deploy armed it

core-api, 03:35:42Z (migration 0025 applied, routes mounted):

```
"strategy briefs ENABLED","daily_cap_usd":"6","daily_max":6,"max_open":2
"routes mounted; service is ready"
```

agent-runner, 03:35:41Z:

```
"agent-runner: brief worker spawned (BRIEF_WORKER_ENABLED=true)"
"brief worker: llm provider resolved","mode":"anthropic (live)","cap_usd":"2"
"agent-runner: llm provider resolved","mode":"mock"
```

The worker's scoped settings (`BRIEF_LLM_*`) put it on Anthropic live. The
shared router, used by the scheduled factory, stayed on mock. The worker did
not stop: `PromoteConfig` had submission armed, and every prompt was present.

## The run

The operator queued an MSFT long-only brief on `/factory`. The objective was
"Buy pullbacks to the 20-day mean in an uptrend; exit on a close below the
50-day mean."

core-api, 03:48:52Z:

```
"strategy brief queued","id":"brief_dfd7ba88908e4cd585acd5d07d661990","strategy_id":"msft-us-0a74","instrument":"MSFT.US"
```

The operator's screenshot, taken while it authored, shows:
- **Worker line:** "Authoring a strategy on anthropic (live, spends money) (msft-us-0a74: the agents are writing it)".
- **Budget line:** "LLM spend on briefs today $0 of $6 · Held for runs in progress $2 · Remaining $4 · Briefs today 1 of 6 · Open 1 of 2".
- **The row:** AUTHORING, runs 1/2.

agent-runner:

```
03:48:56.749Z "brief worker: claimed","brief":"brief_dfd7ba88908e4cd585acd5d07d661990","instrument":"MSFT.US","strategy_id":"msft-us-0a74","run_id":1,"remaining_usd":"4"
03:48:57.904Z "anthropic: model rejects temperature; omitting it from now on","model":"claude-haiku-5-5"
03:49:06.943Z "anthropic: model rejects temperature; omitting it from now on","model":"claude-opus-5-5"
03:49:20.820Z "promote: submitted to the registry","spec_id":"msft-us-0a74","version":1,"verdict":"Fail","status":"Rejected"
03:49:20.826Z "brief worker: result reported","brief":"brief_dfd7ba88908e4cd585acd5d07d661990","strategy_id":"msft-us-0a74","version":1,"registry_status":"Rejected","cost_usd":"0.0516333","core_status":"\"done\""
```

## What this shows

- **The daily ceiling is held at claim.** The claim left `remaining_usd: 4`:
  $6 cap − $0 spent − the run's own $2 cap. The screenshot's "held $2,
  remaining $4" is the same arithmetic, read back by the UI.
- **Both tiers ran live.** Haiku 5.5 (cheap: analyst and debate) and Opus 5.5
  (frontier: architect and critic) both answered. The provider learned on the
  first call that each model refuses `temperature`, and then carried on.
- **The version landed in the brief's lineage.** `msft-us-0a74` v1 was
  registered and core-api's gate judged it: **Rejected**. The worker's local
  pre-gate said Fail too. The brief closed `done` on core-api's record, not the
  worker's.
- **The run stayed far inside its cap:** $0.0516 of $2.
- **Nothing traded.** A rejected version cannot be activated, no activation
  was attempted, and the reconcile sweep saw no orders.

## Not shown here

- Why the gate rejected v1. Its violations are in the version's promotion
  record, which the brief's Result column and the strategy page render; the
  logs do not carry them.
- The rest of the C11 checklist:
  - a brief cancelled while queued;
  - a crypto brief failing `insufficient_history` at $0 before the first
    crypto backfill;
  - the non-admin and service-token refusals on the live host.

  Each is covered by `briefs_http_it.rs` and `brief_worker_it.rs`, not yet on
  the host.
- The UI review fixes (`e09b3fc`) were not deployed during this run. The
  Cost column's "$0" in the screenshot, shown while the run was in progress,
  is review finding 2, fixed there.
