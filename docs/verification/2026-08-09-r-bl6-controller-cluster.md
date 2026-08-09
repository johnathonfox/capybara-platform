# R-BL6 — strategy-controller on a cluster: verification record

**Date:** 2026-08-09
**Cluster:** k3d `k3d-capybara`, namespace `trading`. Controller image as
deployed 2026-08-06 (`strategy-controller`, 1/1 Running).
No broker involved.

## What was verified

A strategy was activated directly in the cluster's registry and the controller
was watched. Reconcile interval ~10s.

| Property | Method | Result |
|---|---|---|
| Creates a runner per active strategy | Activated `rbl6-verify` v1 | `created runner … deployment=bot-runtime-rbl6-verify` within 20s |
| The Deployment is correctly parameterised | Read the created spec | `STRATEGY_ID=rbl6-verify`, `ACTIVE_POLL_SECS=30` |
| **Idempotent** | Let two further passes run | No second "created runner", exactly one Deployment, no error |
| **Creates only, never deletes** | Removed the active pointer | Deployment **still present** afterwards |
| Refuses an unusable id without dying | Activated `rbl6_bad_name` | `refused: 1`, no Deployment, and the loop **kept reconciling** |

The DNS-1123 refusal is the one that could have been a landmine: an id that
cannot become a Kubernetes name is rejected per-strategy and logged, rather than
propagating an error that would stop the whole pass. Other strategies in the
same pass are unaffected.

## The finding worth keeping: a created runner is not a running one

The created Deployment's pod went `ImagePullBackOff` (the `bot-runtime` image is
not present in this cluster's registry — a pre-existing environment issue, also
affecting `gateway` and `mcp-server`). The controller nonetheless reported:

```
reconcile pass complete  active=1 created=1 still_missing=0 refused=0
```

**That is correct, and it is the point.** `still_missing` counts Deployments the
controller failed to *create*. It has no visibility into whether the pod ever
runs. So the strategy was `active` with nothing executing, and the controller's
own telemetry said everything was fine.

This is precisely the gap R-BL6's heartbeat alarm exists to close, and it means
the controller and the alarm are **not** redundant: the controller guarantees a
Deployment exists, the heartbeat is the only thing that can say a process is
alive. The alarm could not be exercised here — this cluster's `core-api` image
predates migration `0013`, so `strategy_heartbeats` does not exist in it. The
alarm itself is verified against a running core-api in
`docs/verification/2026-08-09-r-bl7-activation-ui.md`
(`never_deployed` → clean → `stale`).

## Not a defect, though it looked like one

The controller had logged **nothing but NTP warnings for three days** while
sitting 1/1 Ready — the exact "looks fine, does nothing" signature this backlog
is full of.

It is correct. `reconcile_once` logs its completion only
`if !to_create.is_empty() || !refused.is_empty()`, so an empty registry produces
a silent pass. The registry was empty: the database was reset on 2026-08-06 at
16:49 (`relation "strategy_active_versions" does not exist` in the log at that
timestamp), and nothing had been activated since.

**But the ambiguity is real**: "reconciling correctly with nothing to do" and
"the loop is dead" are indistinguishable from the outside. That is the same
ambiguity the protective sweep was given a log line for on 2026-08-04 — *"a
sweep that examines a live unprotected position and decides to do nothing must
not look identical to a sweep with no work"* — and the same one the heartbeat
was designed to remove for bot-runtime. Filed as `R-BL6a` rather than fixed
here, because it is a change to a service this run only observed.

## Prior evidence, now superseded

The controller's own log from 2026-08-06 shows it creating
`bot-runtime-smoke-alpha` and refusing `smoke_bad_name`. So it had worked in a
cluster before — but no record was written, which is why the entry stayed open
and why a memory claiming it was "proven in-cluster" was retracted on
2026-08-06 as unevidenced. This record is that evidence.

## Cleanup

`bot-runtime-rbl6-verify` deleted (the controller never deletes, so this is
manual by design), both test strategies and their pointers removed,
`strategy_active_versions` back to 0 rows. No other cluster state was touched;
the pre-existing `ImagePullBackOff` pods for `gateway`, `mcp-server` and the
older `bot-runtime` replicaset were left exactly as found.
