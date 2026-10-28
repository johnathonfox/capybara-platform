# Trade ideas: arming, watching and disarming the two workers

DECISIONS 21. Two workers produce trade ideas. Neither trades: an idea only
pre-fills the operator's order ticket (`/trading/idea/:id`), and the
operator's own submit goes through the normal gateway → OMS → risk → Alpaca
path.

| Worker | Where | What it does | Costs |
|---|---|---|---|
| idea-scout | `idea-scout` Deployment | Runs a daily scan of the US equity universe (after the close, or premarket for the session before), posts ranked candidates to core-api, then gathers each claimed idea's context (bars, news, earnings, profile, macro) | Vendor API calls (Alpaca paper data, Massive, Finnhub, FRED) |
| idea committee | `agent-runner` (B6 worker) | Claims a ready idea and runs the analyst → debate → trader → risk-manager pipeline. core-api then re-runs the deterministic gate on the result | **LLM money**: capped per run (`IDEA_RUN_CAP_USD`, default $2) and per day by core-api (`IDEA_DAILY_COST_CAP_USD`, default $20) |

**Off by default, and on automatically on the paper host.**
- `IDEA_SCOUT_ENABLED=false` and `IDEA_WORKER_ENABLED=false` are set in
  `deploy/k8s/base`.
- The **devbox** overlay (`capybara-paper`) turns both on, so ideas run every
  trading day there with no operator action (decision 2026-10-03). Daily
  cap: $5. Per-run cap: $2.
- `scripts/check_overlay_policy.py` (CI) fails if any other overlay (`local`,
  `ci`, `livebox`, `prod`) renders them anything but false.

## The automatic devbox day

Unless an admin has paused the daily idea scan on the Ideas screen (below),
which shows who paused it and when:

1. **08:30 ET (5:30 AM PT), weekdays:** idea-scout scans the latest
   completed session (Monday's run covers Friday), posts up to 5 candidates,
   then gathers their context. It makes up to 3 attempts a day if a vendor
   errors. Saturday and Sunday never scan.
2. **As each idea reaches `ready`:** the committee claims and analyzes it on
   Anthropic. It reads its own scoped settings (`IDEA_LLM_PROVIDER`,
   `IDEA_LLM_LIVE_ENABLED`, `IDEA_LLM_PRICE_*`, `IDEA_LLM_TOKEN_FLOOR_*`).
   The strategy factory in the same agent-runner reads the shared `LLM_*`
   keys; it is live on Anthropic on the paper host since 2026-10-17.
3. **Results:** around the 09:30 ET open the Ideas screen on the devbox UI
   shows each idea as `analyzed`, with core-api's gate report, or `rejected`,
   with the committee's reasons. An idea still being analysed at the open
   lands a few minutes later.

**Submitting from devbox.** Since 2026-10-03 the devbox order path is armed
on that host's own Alpaca paper account, so **Load into ticket and Submit
both work there**. The order goes to devbox's account, not the k3d cluster's.

**Before the first automatic day:** add four secrets to the
`capybara-paper` GitHub environment, where the database password already
lives (GitHub → Settings → Environments → capybara-paper → Environment
secrets):

- `MASSIVE_API_KEY`
- `FINNHUB_API_KEY`
- `FRED_API_KEY`
- `ANTHROPIC_API_KEY`

The deploy job's "Trade-idea credentials" step copies them into the host's
`trading-secrets`. A secret left empty never blanks a key that is already
there. The step also generates `BOT_SERVICE_TOKEN` once on the host.

Also add `ALPACA_KEY_ID` and `ALPACA_SECRET_KEY` (paper keys) to the same
environment. The step stores them on the host as `IDEA_ALPACA_KEY_ID` /
`IDEA_ALPACA_SECRET_KEY`, which only idea-scout reads. No other service there
gets an `ALPACA_*` key, so feed-handlers cannot open a market-data stream on
the account and contend for its two connections (BACKLOG F-15).

If the overlay arms a worker and a key it needs is still missing, the step
fails before anything is applied and names the missing keys.

**To pause the daily scan (when you are not testing it):** on the Ideas
screen, an admin presses **Pause** next to "Daily idea scan" and confirms
(DECISIONS 26).
- **What stops:**
  - no scheduled scan runs; a scan due today is marked done with the note
    "paused";
  - core-api refuses scan candidates;
  - the committee and context gathering skip unanalysed scan ideas. They wait,
    and expire after 24 hours.
- **What keeps working:** your own **Analyze** requests are gathered and
  graded as before. Analyze on a symbol that has a waiting scan idea releases
  that idea to the committee.
- **What the screen shows:** the pause, who set it and when, on the Ideas
  screen and in the pipeline strip. The committee row reads idle rather than
  stuck.
- **Lifting it:** **Resume** starts again from the next 08:30 ET slot. It
  never scans the same day it was paused through:
  - a resume at or after 08:30 ET means no scan that day, even across a
    deploy, because the scout reads when the setting last changed;
  - a resume before 08:30 ET lets that morning's scan run.

  Scan ideas still waiting and not yet expired are graded once resumed.
- **Where it is stored:** in core-api's database (`admin_settings`, with
  every change in `admin_setting_history`). It survives deploys and restarts.
- **While paused, Analyze runs get no macro snapshot**, because only a scan
  stores one. This already happens at weekends.

**To stop everything (a full stop, Analyze included):** set the two
`*_ENABLED` lines in `deploy/k8s/overlays/devbox/kustomization.yaml` to false
and merge. For an immediate stop without a merge:
`kubectl -n trading set env deploy/idea-scout IDEA_SCOUT_ENABLED=false` (and
`deploy/agent-runner IDEA_WORKER_ENABLED=false`). Remove those again with
`KEY-` before re-enabling, because a deploy does not undo them. Where the
scout is off, the Ideas screen offers no pause control: the setting can only
pause what env arms.

## What the scan ranks: two funnels (F-44 D)

`IDEA_SCAN_FUNNEL` picks one. Base and the code default are `movers`. The
devbox overlay sets `swing` (operator decision 2026-10-24) for the five-day
live gate below.

| Funnel | What it posts | `rank_facts.funnel` |
|---|---|---|
| `movers` | The session's biggest movers by v1's composite, with a +1000 bonus for the Alpaca screener's top movers. No direction hint. | `movers_v1` |
| `swing` | Liquid names (at least $5 and $20M of dollar volume), with corporate actions, frenzies and pinned takeovers dropped. Each has a named setup whose level, stop and reward-to-risk already meet the gate's limits. The hint is the setup's side. | `swing_v1` |

**The swing funnel on the paper host:**
- **Breakout setups only.** `IDEA_SWING_SETUPS=base_break,base_breakdown`:
  in the dry run the pullback setups hit their target first on 0 of 32.
  Expect mostly shorts: replayed over 16 sessions with this setting, 47 of
  70 candidates were `base_breakdown` shorts.
- **Up to 5 candidates a scan.** `IDEA_SWING_MAX_PER_SETUP` counts per
  family. With one family armed, the default 3 would cap a scan at 3, so
  the devbox sets it to 5.
- **The direction hint binds.** `IDEA_SWING_HINT=setup` hints the setup's
  side, and core-api's gate fails an idea that goes against it
  (`DirectionHintMismatch`). If that happens on more than 1 scan run in 5,
  step the hint down to `structural` (long-only on names that cannot be
  shorted, otherwise no hint) or `off`, with one values line.
- **Why a name was or was not picked.**
  - On the Ideas screen, the Idea pipeline strip's Scanner row names the
    funnel (`funnel swing_v1`). The "Latest recorded scan" line lists that
    scan's drop counts in words. Each reason is a constant in
    `contracts::idea_ops::drop_reason`: for example `move_too_extended`,
    `corporate_action` and `pinned_after_gap`.
  - A source the scan carried on without shows as a DEGRADED line. These
    are the keys in `contracts::idea_ops::degraded::ALL`. The swing funnel
    can record `asset_list_unavailable`, `universe_facts_unavailable`,
    `corporate_actions_unavailable`, `benchmark_unavailable`,
    `earnings_calendar_unavailable` and `snapshots_unavailable`.
    `bars_unavailable` is not one of them: it is a per-symbol drop, "no
    daily bars".
  - The idea page's "Why the scanner picked it" shows **Funnel** and
    **Setup** (name and side), then price, day change, volume, spread and
    news. "Shortable" and "ATR(14)" are under "Data it was judged against",
    from the gathered context.
  - The rest of the swing ranking facts are stored with the idea
    (`trade_ideas.rank_facts`) but not shown on the page yet: the setup's
    level, invalidation, target and reward to risk, the structure (SMAs,
    ATR, 20-session return against SPY), shortability and borrow, the
    universe facts, and the corporate actions checked.
  - The facts are a sort key, not a forecast. core-api's gate recomputes
    every level.

**To flip back to `movers`:** set `IDEA_SCAN_FUNNEL=movers` in
`deploy/k8s/overlays/devbox/kustomization.yaml` and merge. For an immediate
stop without a merge:
`kubectl -n trading set env deploy/idea-scout IDEA_SCAN_FUNNEL=movers`.
A deploy does not undo it, so remove it with `IDEA_SCAN_FUNNEL-` once the
values file should apply again. To arm all six setups again,
delete both the `IDEA_SWING_SETUPS` and the `IDEA_SWING_MAX_PER_SETUP`
lines. That returns to the setting the dry run passed: six setups at 3 per
family. At 5 per family with 5 a scan, the quota would never fire, and one
family could fill a scan.

**The live gate (five scan days from 2026-10-26).** Check after each
morning's committee runs, from the Ideas screen and the idea pages. Each of
these must hold over the five:
- at least 40% of scan ideas approved by the risk manager and passing the
  gate;
- no `no_trade` that names a corporate action, a penny stock or frenzy, or
  non-shortability;
- no `ShortNotShortable` violation on a scan idea;
- `DirectionHintMismatch` on at most 1 scan run in 5, or the hint steps
  down;
- no scan day with 0 candidates for a funnel reason. A failed vendor is not
  a funnel reason.

**Paused days do not count.**
- **A day the scout skipped for the pause** (no scan recorded for the date;
  its line read "Paused by an admin") is not a scan day. It neither counts
  toward the five nor fails the 0-candidate clause. That includes a pause
  set after the slot, while the scan ran or between failed attempts, and a
  resume after the slot.
- **A scan day is void only when the pause may have cost it a verdict:** one
  of its scan ideas expired without one, and the scan was paused at some time
  between that idea's `created_at` and its `expires_at` (a paused interval of
  the setting's history overlaps the idea's life). An idea the pause held
  until shortly before its expiry, and that the committee then did not reach,
  counts too. The 40% denominator would otherwise count an idea the pause
  kept from the committee.
  - A pause after the scan posted does not void the day by itself. A day
    with 0 candidates, or whose scan ideas were all graded (before the
    pause, or after a resume within their 24 hours), stays a scan day and
    counts.
- **The five days move later** by the number of paused and void days.
- **The record** lists both kinds with their rows from
  `GET /settings/idea_daily_scan/history`, and a void day's expired ideas.

The committee's spend stays inside the daily cap ($5). The record goes in
`docs/verification/<date>-f44d-scan-live.md`. The dry run that came before
it is `docs/verification/2026-10-24-f44d-scan-dryrun.md`.

## Arming elsewhere (a manual session)

Everything below is for arming the workers by hand where they are off, such
as a verification session on k3d.

## Before arming

1. **Credentials in `trading-secrets`.** You need `ALPACA_KEY_ID` and
   `ALPACA_SECRET_KEY` (paper), `MASSIVE_API_KEY`, `FINNHUB_API_KEY`,
   `FRED_API_KEY`, `BOT_SERVICE_TOKEN`, and `ANTHROPIC_API_KEY` for the
   committee.
   - On k3d, `deploy/k3d/bootstrap.sh` passes all of them through from the
     environment (`set -a; source .env; set +a`).
   - On a bare k3s host, add any that are missing, one key at a time:

     ```
     kubectl -n trading patch secret trading-secrets --type merge \
       -p "{\"data\":{\"FRED_API_KEY\":\"$(printf %s "$FRED_API_KEY" | base64 -w0)\"}}"
     ```

   idea-scout refuses to arm if any of its keys is missing or empty. It
   exits at startup naming the key, rather than scanning with a source
   silently absent.
2. **The committee uses scoped LLM settings.** Set `IDEA_LLM_*`, not
   `LLM_*`, so a strategy factory in the same agent-runner keeps its own
   provider. With no `IDEA_LLM_*` set, the committee falls back to the shared
   `LLM_*` keys. Its models are scoped the same way:
   `IDEA_ANTHROPIC_MODEL_FRONTIER` / `_CHEAP` before the shared
   `ANTHROPIC_MODEL_*`. Change `IDEA_LLM_PRICE_*` with them. The boot line
   "idea worker: llm provider resolved" names the two models in use.
3. **Know what the account holds.** Only one broker account and one operator
   exist (principle 9). Ideas never place orders, but a session that ends
   with you submitting one should start from a known position list.

## Arm idea-scout

```
kubectl -n trading set env deploy/idea-scout \
  IDEA_SCOUT_ENABLED=true
kubectl -n trading rollout status deploy/idea-scout
kubectl -n trading logs deploy/idea-scout | grep -E 'idea-scout (armed|disabled)'
```

- **When it scans:** weekdays at `IDEA_SCAN_AT_ET` (default 17:00 ET), up to
  3 attempts per day. At or after the 16:00 ET close it scans that day's
  session. Before it (premarket) it scans the latest session before today.
  Either way it walks back over weekends and holidays to the newest session
  with data. A process that already posted that session posts nothing.
- **Running a scan now** (for a verification session), set the time below the
  current ET clock: `IDEA_SCAN_AT_ET=00:00`. It scans once (the latest
  completed session) and then only gathers contexts.

What to check:
- `idea_scans` gets a row for the session.
- `trade_ideas` gets up to `IDEA_SCAN_TOP_N` (default 5) `pending` rows.
- Each idea moves `pending` → `gathering` → `ready` as its context is
  stored, and the Ideas screen shows the same.
- Metrics: `idea_scout_scans_total`, `idea_scout_candidates_total`,
  `idea_scout_contexts_total`, `idea_scout_context_failures_total`,
  `idea_scout_errors_total`.

## Arm the committee (spends money)

```
kubectl -n trading set env deploy/agent-runner \
  IDEA_WORKER_ENABLED=true \
  IDEA_LLM_PROVIDER=anthropic IDEA_LLM_LIVE_ENABLED=true \
  ANTHROPIC_MODEL_FRONTIER=claude-opus-5-5 ANTHROPIC_MODEL_CHEAP=claude-haiku-5-5 \
  IDEA_LLM_PRICE_FRONTIER_IN_PER_1K=0.004 IDEA_LLM_PRICE_FRONTIER_OUT_PER_1K=0.02 \
  IDEA_LLM_PRICE_CHEAP_IN_PER_1K=0.0001 IDEA_LLM_PRICE_CHEAP_OUT_PER_1K=0.0005 \
  IDEA_LLM_TOKEN_FLOOR_CHEAP=2048 \
  IDEA_RUN_CAP_USD=2
kubectl -n trading rollout status deploy/agent-runner
kubectl -n trading logs deploy/agent-runner | grep 'idea worker'
```

**About the prices.** Frontier is Claude Opus 5.5 at $4/$20 per MTok. Cheap
is Claude Haiku 5.5 at $0.10/$0.50 per MTok for prompts of 100K tokens or
fewer, and $0.50/$2.50 above that; no committee prompt comes near 100K. The
2026-10-02 B6 run used Claude Haiku 4.5 at $1/$5. Check current pricing
before relying on them. The per-run cap is only as honest as these numbers.
The budget layer refuses to boot with zero prices, so a forgotten price
fails loudly.

**About Haiku 5.5.** It thinks by default (effort `medium`), and thinking
counts toward `max_tokens`, hence the cheap floor of 2048. It accepts only
the default temperature: the provider learns that from the first 400 and
omits the field from then on (one log line, "model rejects temperature").
A safety refusal fails the run as `model refused (<category>)` and is not
retried; a `max_tokens (N) spent before any text` failure means the floor
is too low.

**Turning down the daily cap** for one session, on core-api:

```
kubectl -n trading set env deploy/core-api IDEA_DAILY_COST_CAP_USD=2
```

After that, core-api refuses any claim once the day's recorded run costs
reach the cap. `GET /ideas/budget` shows the day's spend and the cap, and the
Ideas screen shows the same line.

**What a run produces:**
- An idea goes `ready` → `analyzing` → `analyzed`, or `rejected` with core-api's
  own gate report.
- `idea_runs` records the cost, the tokens and the outcome.
- A failed run backs off. It does not retry in a tight loop.

## Earnings already reported (DECISIONS 27)

A report counts as **out** once its New York date is past, once today's
before-open report meets the 09:30 open, once today's during-market report
meets the 16:00 close, or once Finnhub has actual figures for it. An
after-close or untimed report dated today stays upcoming until Finnhub has
actuals.
- **The scan's blackout and "Next earnings"** look only at reports not yet
  out. A stock that reported this morning is not blacked out.
- **The context** also reads the calendar `IDEA_EARNINGS_LOOKBACK_DAYS` (5)
  calendar days back. For the latest report out in that window it stores:
  - how many trading days ago it came out;
  - the EPS and revenue surprise against the calendar's estimate;
  - the counts of Massive's sentiment labels for the symbol on up to
    `IDEA_REPORT_NEWS_LIMIT` (20) articles since the report. Only labels are
    kept, never the text. The source chip `report_news` says whether that
    call worked; it is absent when no report is out.
- **The gate** shows the flag "Earnings already reported, N trading days
  ago" instead of "Next earnings date unknown". It is a flag: it never fails
  an idea, and nothing gates on the sentiment.
- **The idea page** shows "Last earnings (already out)" with the figures and
  the label counts under "Data it was judged against".

## Use an idea

Before loading it, the idea's page shows how it was reached:
- **How the committee got there:** every step of the latest run in order
  (analysts, the news summary, bull, bear, research manager, trader, risk
  manager), each with its model, tokens and time (runs from 2026-10-04 on;
  older runs show the text only). Earlier runs can be picked.
- **Why the scanner picked it:** the ranking facts, for scan ideas. A
  shortlist, not a forecast.
- **Timeline** and **Agent runs:** when it was created, decided, loaded and
  submitted; each run's duration, cost, tokens and models. If agent-runner's
  own gate disagreed with core-api's, the runs section says so. core-api's
  verdict is the one that counts.

1. Open the idea on the Ideas screen and choose **Load into ticket**.
2. Enter dollars. The panel converts them to whole shares at the entry and
   fills the ticket as a bracket with the idea's stop and target.
3. Review and submit it yourself. Every risk gate runs as on any order.
4. The order records `idea_id`. The idea moves to `submitted` only after the
   broker accepts the order.

**Symbols outside `instruments.yaml`** (most scan output) also need
core-api's operator gate (DECISIONS 20). On the paper host the devbox overlay
arms it (`SUBMIT_DYNAMIC_EQUITIES=true`, operator decision 2026-10-19), so
there is nothing to set. Anywhere else, arm it for the session:

```
kubectl -n trading set env deploy/core-api SUBMIT_DYNAMIC_EQUITIES=true
```

Only an operator session may open such a symbol. Closes, flatten and panic
never consult this flag. Removing the override below puts the overlay's value
back: `true` on the paper host, `false` everywhere else.

## Disarm (always, at the end of a manual session)

**A deploy does NOT undo `kubectl set env`.** Client-side `apply` keeps `env:`
entries it never applied. So remove them explicitly. The trailing `-` deletes
the variable, which puts the base value (`false`) back in force:

```
kubectl -n trading set env deploy/idea-scout IDEA_SCOUT_ENABLED- IDEA_SCAN_AT_ET-
kubectl -n trading set env deploy/agent-runner IDEA_WORKER_ENABLED- \
  IDEA_LLM_PROVIDER- IDEA_LLM_LIVE_ENABLED- ANTHROPIC_MODEL_FRONTIER- ANTHROPIC_MODEL_CHEAP- \
  IDEA_LLM_PRICE_FRONTIER_IN_PER_1K- IDEA_LLM_PRICE_FRONTIER_OUT_PER_1K- \
  IDEA_LLM_PRICE_CHEAP_IN_PER_1K- IDEA_LLM_PRICE_CHEAP_OUT_PER_1K- IDEA_LLM_TOKEN_FLOOR_CHEAP- IDEA_RUN_CAP_USD-
kubectl -n trading set env deploy/core-api IDEA_DAILY_COST_CAP_USD- SUBMIT_DYNAMIC_EQUITIES-
```

Then check that nothing is left. Both commands should print nothing:

```
for d in idea-scout agent-runner core-api; do
  kubectl -n trading get deploy "$d" -o jsonpath='{range .spec.template.spec.containers[0].env[*]}{.name}={.value}{"\n"}{end}'
done | grep -E 'IDEA_|LLM_|ANTHROPIC_MODEL|SUBMIT_DYNAMIC'
kubectl -n trading logs deploy/idea-scout --since=2m | grep -c 'idea-scout armed'   # 0
```

## Record the session

An armed session goes in `docs/verification/` like any live-paper evidence:

- the commit deployed;
- which workers were armed, and for how long;
- `idea_scans` and `trade_ideas` counts by status;
- each `idea_runs` cost, and the day's total against the cap;
- whether any idea was loaded and submitted;
- the account state at the end;
- the disarm check output.
