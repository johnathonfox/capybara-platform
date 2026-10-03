# Trade ideas: arming, watching and disarming the two workers

DECISIONS 21. Two workers produce trade ideas. Neither trades: an idea only
pre-fills the operator's order ticket (`/trading/idea/:id`), and the
operator's own submit goes through the normal gateway → OMS → risk → Alpaca
path.

| Worker | Where | What it does | Costs |
|---|---|---|---|
| idea-scout | `idea-scout` Deployment | Runs a post-close scan of the US equity universe, posts ranked candidates to core-api, then gathers each claimed idea's context (bars, news, earnings, profile, macro) | Vendor API calls (Alpaca paper data, Massive, Finnhub, FRED) |
| idea committee | `agent-runner` (B6 worker) | Claims a ready idea and runs the analyst → debate → trader → risk-manager pipeline. core-api then re-runs the deterministic gate on the result | **LLM money**: capped per run (`IDEA_RUN_CAP_USD`, default $2) and per day by core-api (`IDEA_DAILY_COST_CAP_USD`, default $20) |

**Both are off by default.**
- `IDEA_SCOUT_ENABLED=false` and `IDEA_WORKER_ENABLED=false` are set in
  `deploy/k8s/base`.
- `scripts/check_overlay_policy.py` (CI) fails if any overlay renders anything
  else.

So arming a worker is always a deliberate act in a running cluster, never a
values-file change.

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
2. **The factory scheduler must be off in agent-runner**
   (`FACTORY_SCHEDULE_ENABLED` unset or `false`; it defaults off). The
   committee reads the same `LLM_PROVIDER` as the strategy factory. Switching
   agent-runner to a live provider for ideas would also make a running
   factory spend on that provider.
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

- **When it scans:** daily at `IDEA_SCAN_AT_ET` (default 17:00 ET, after the
  close), up to 3 attempts per day.
- **Running a scan now** (for a verification session), set the time below the
  current ET clock: `IDEA_SCAN_AT_ET=00:00`. It scans once for today and then
  only gathers contexts.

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
  LLM_PROVIDER=anthropic LLM_LIVE_ENABLED=true \
  ANTHROPIC_MODEL_FRONTIER=claude-opus-5-5 ANTHROPIC_MODEL_CHEAP=claude-haiku-4-5 \
  LLM_PRICE_FRONTIER_IN_PER_1K=0.004 LLM_PRICE_FRONTIER_OUT_PER_1K=0.02 \
  LLM_PRICE_CHEAP_IN_PER_1K=0.001 LLM_PRICE_CHEAP_OUT_PER_1K=0.005 \
  IDEA_RUN_CAP_USD=2
kubectl -n trading rollout status deploy/agent-runner
kubectl -n trading logs deploy/agent-runner | grep 'idea worker'
```

**About the prices.** They are what the 2026-10-02 B6 run used ($4/$20 per
MTok frontier, $1/$5 cheap). Check current pricing before relying on them.
The per-run cap is only as honest as these numbers. The budget layer refuses
to boot with zero prices, so a forgotten price fails loudly.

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

## Use an idea

1. Open the idea on the Ideas screen and choose **Load into ticket**.
2. Enter dollars. The panel converts them to whole shares at the entry and
   fills the ticket as a bracket with the idea's stop and target.
3. Review and submit it yourself. Every risk gate runs as on any order.
4. The order records `idea_id`. The idea moves to `submitted` only after the
   broker accepts the order.

**Symbols outside `instruments.yaml`** (most scan output) also need
core-api's operator gate (DECISIONS 20):

```
kubectl -n trading set env deploy/core-api SUBMIT_DYNAMIC_EQUITIES=true
```

Only an operator session may open such a symbol. Closes, flatten and panic
never consult this flag.

## Disarm (always, at the end of the session)

**A deploy does NOT undo `kubectl set env`.** Client-side `apply` keeps `env:`
entries it never applied. So remove them explicitly. The trailing `-` deletes
the variable, which puts the base value (`false`) back in force:

```
kubectl -n trading set env deploy/idea-scout IDEA_SCOUT_ENABLED- IDEA_SCAN_AT_ET-
kubectl -n trading set env deploy/agent-runner IDEA_WORKER_ENABLED- \
  LLM_PROVIDER- LLM_LIVE_ENABLED- ANTHROPIC_MODEL_FRONTIER- ANTHROPIC_MODEL_CHEAP- \
  LLM_PRICE_FRONTIER_IN_PER_1K- LLM_PRICE_FRONTIER_OUT_PER_1K- \
  LLM_PRICE_CHEAP_IN_PER_1K- LLM_PRICE_CHEAP_OUT_PER_1K- IDEA_RUN_CAP_USD-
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
