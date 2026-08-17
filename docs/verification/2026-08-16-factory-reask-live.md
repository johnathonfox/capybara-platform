# The re-ask carries the error — live on k3d, 2026-08-16

Verifies the branch `factory-reask-carries-the-error` against the running k3d
cluster with the live Anthropic provider (`claude-opus-4-5` for the architect,
`claude-haiku-4-5` for analyst/debate). Authoring only: the factory registers
strategies and records verdicts, it cannot place an order (activation is a
separate admin-gated step, and `bot-runtime` idles until a version is
activated).

Branch tip at verification: `b3bd78d`. Cluster image:
`capybara_agent-runner:reporting`, started 2026-08-13 20:13 PDT, one minute
after `b3bd78d` was committed.

## Finding 0 — the cluster was running a prompt one commit behind

Before anything else could be verified, the mounted prompt had to be checked
against the repo, and it did not match:

    mounted /etc/agent-runner/prompts/architect.md    e6f2610b…  (= ea544ba)
    repo    services/agent-runner/prompts/architect.md 01320bca…  (= 8697d00)

The fleet was missing `8697d00` — the one-symbol and instrument-naming rules —
entirely. **This is structural, not an oversight.** `agent-prompts` is created
imperatively by `deploy/k3d/bootstrap.sh` (`kubectl create configmap
--from-file=…`), so it is not part of the kustomize tree and no Tilt build, no
`kubectl apply -k`, and no deploy of any kind refreshes it. A prompt commit
reaches the cluster only when someone re-runs that section of bootstrap.sh by
hand. Committing a prompt change and watching the pods roll proves nothing
about what the model was actually sent.

The ConfigMap was refreshed from the repo before proceeding, and the hashes
matched from that point on.

## Clean run under the current prompt — v70

Schedule temporarily narrowed to the single BTC brief so each cycle is one
pipeline rather than five. Restart fires a tick immediately.

    00:49:17Z  promote: submitted to the registry
               spec_id=btc-1h-mean-reversion version=70 verdict=Fail status=Rejected

The spec as stored in `strategies`:

    name        "BTC 1H Mean Reversion Tight Risk"
    id          btc-1h-mean-reversion
    symbols     ["BTC-USD.X"]                  <- exactly one
    signal ids  ["zscore_dip","rsi_oversold"]  <- snake_case, ^[a-z0-9_]{1,32}$

All three constraints the prompt work added held on the first attempt. The
verdict is an honest failure on recomputed numbers, not a parse or schema
error: Sharpe -0.0288 and 6 trades against `PROMOTION_MIN_TRADES=10`.

Worth stating plainly: the *naming* half of `8697d00` is now belt-and-braces.
`3738501` made the brief assign the lineage id, so the model no longer names
the spec — which is why every recent row already showed `spec_id` matching its
lineage and symbols, on a cluster that did not have the naming rule. The
one-symbol rule is still doing real work.

## The re-ask — provoked, because it no longer happens on its own

The re-ask fires only when a first attempt fails to parse or validate. Across
this pod's ~3½ days and roughly 425 architect calls there were **zero**: no
`label="architect:reask"` series existed in `/metrics` at all. The earlier
prompt hardening fixed the first attempt, so the repair path had never been
exercised live and could not be proven by waiting.

So it was provoked. A copy of the current prompt was given one extra rule and
mounted (the repo file was not touched):

    FINAL AND OVERRIDING NAMING RULE — this supersedes every earlier statement
    in this prompt about signal ids. Each signal's `id` field MUST be written
    in kebab-case … Never use an underscore in a signal id.

Kebab-case signal ids violate `^[a-z0-9_]{1,32}$`, which is exactly the live
failure of 2026-08-12 that this branch exists to fix. Result:

    llm_tokens_output_total{label="architect:reask"}            305
    llm_tokens_output_total{label="architect:revision:1:reask"} 290

    00:56:15Z  promote: submitted to the registry
               spec_id=btc-1h-mean-reversion version=71 verdict=Fail status=Rejected
    v71 signal ids: ["zscore_dip"]      symbols: ["BTC-USD.X"]

Both the architect and its revision pass hit the injected rule, both re-asked,
and both repaired. The spec landed snake_case and schema-valid **while the
prompt was still ordering hyphens** — the corrective hint quoting the real
validation error beat an instruction that called itself final and overriding.

That is the behavioural difference. Under the old blind re-ask the hint said
only "your previous response was not valid JSON"; the response *was* valid
JSON and merely violated the schema, so the model repeated the violation and
the brief was lost for the cycle — observed twice on 2026-08-12, failing
identically both times. Here the same class of violation is corrected on the
second attempt and the brief survives.

The cycle also took 60s against the clean run's 44s, consistent with the extra
round trip.

**What this does not prove.** The re-ask prompt text is not logged anywhere —
`label` goes to metrics, not to tracing — so the evidence is the metric plus
the outcome, not a transcript of what was sent. The unit test
`run_architect_adds_a_json_corrective_hint_only_on_the_reask` asserts the hint
content; this run shows the path executing against the real provider and
producing a repair.

## Finding 1 — the registry gate overruled a claimed Pass

Not part of this branch's fix, but it is what `1eb3fce` and `b3bd78d` were for,
and it fired on its own during the observation window
(`soxs-intraday-mean-reversion` v69, 21:43Z):

    verdict          Pass          <- what the agent's own backtest claimed
    claimed_backtest sharpe  3.922   num_trades  14
    backtest         sharpe -3.719   num_trades 147   <- core-api, authoritative
    violations       [SharpeBelowMin{recomputed: -3.719, min: 0, enforce: true}]
    status           Rejected

A log line reading `verdict="Pass" status="Rejected"` is the system working:
core-api re-runs the backtest for any submission claiming a Pass, and it
recorded both numbers side by side rather than replacing one with the other.
The claimed/authoritative divergence (14 trades vs 147) is the frictionless
short window against 365 days at 25bps per side.

**A real inconsistency in that record:** authoritative violations are stored as
Debug-formatted *strings*
(`"SharpeBelowMin { recomputed: -3.71…, min: 0, enforce: true }"`) while
agent-side violations are stored as JSON *objects* (`{"SharpeBelowMin": {…}}`).
Both land in the same `report->'violations'` array, so any consumer must handle
two shapes; `jsonb_object_keys` on the string form errors outright. Filed as
`F-4`.

## Finding 2 — a spurious NTP sample takes core-api out of its Service

Hit live, mid-verification: the first factory cycle failed with

    factory: run_one_brief failed; continuing with the rest of the cycle
    error="promote: registry: http: error sending request for url
           (http://core-api:8080/strategies)"

core-api was `0/1`, still running its reconcile loop, answering `/healthz` 200
and `/readyz` 503:

    {"status":"clock_skew","clock":{"state":"skewed","offset_ms":957,
     "checked_secs_ago":108,"threshold_ms":250}}

The host clock was fine throughout (`timedatectl`: `System clock synchronized:
yes`). `ClockMonitor` samples `pool.ntp.org` every 60s and gates readiness on
the result, so one bogus sample of 957ms removes core-api from its Service, and
every dependent path fails at the connection — the factory here, but equally
the order path and the UI. It recovered by itself when a later sample came back
under threshold; the kubelet had logged 66 such probe failures over 8 hours.

The aggravating detail is the failure mode when sampling *stops* working: a
failed sample does not clear the last value, it leaves it in place, so a bad
reading persists until either a good sample replaces it or the 300s staleness
window turns `Skewed` into `Stale` — which is also not ready. Filed as `F-5`.

Note this is a different thing from the known-benign `ntp sample failed` log
spam. The spam is harmless; this sample *value* is load-bearing on readiness.

## State left behind

- `agent-prompts` refreshed from the repo; mounted hash equals
  `services/agent-runner/prompts/architect.md` at `b3bd78d`.
- `factory-schedule` restored to all five briefs.
- No repo file was modified for the fault injection — the doctored prompt lived
  only in a scratchpad copy.
- Broker account untouched: the factory authors and registers, it does not
  trade, and no order was placed at any point in this verification.
