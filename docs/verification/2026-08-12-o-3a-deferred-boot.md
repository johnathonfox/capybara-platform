# O-3a live verification — deferred boot on k3d

**Date:** 2026-08-12 (UTC timestamps below are 2026-08-13, past midnight UTC)
**Branch:** `o-3a-deferred-boot`
**Cluster:** k3d `capybara`, namespace `trading`, images rebuilt from the branch
**Spec:** `docs/superpowers/specs/2026-08-12-o-3a-serve-health-before-connecting-design.md`

Both services were proven the way the item demanded: with the dependency
actually gone, watched through the window that used to kill the container, and
then given the dependency back to see whether the same process picked it up.

## core-api / postgres — 301 seconds, same container

The fault was not staged. Re-running `deploy/k3d/bootstrap.sh` rotated
`POSTGRES_PASSWORD` (see "What broke the cluster" below), so the freshly rolled
core-api met a Postgres that rejected it. That is a better test than a
scaled-to-zero dependency: the socket answered and the *authentication* failed,
for five minutes.

```
03:02:31.390 INFO  service listening; health served while booting  service=core-api addr=0.0.0.0:8080
03:02:31.393 WARN  dependency unreachable; retrying  dependency=postgres attempt=0  retry_in_secs=1
             error="error returned from database: password authentication failed for user \"trading\""
03:02:32.396 WARN  … attempt=1 retry_in_secs=2
03:02:34.402 WARN  … attempt=2 retry_in_secs=4
03:02:38.405 WARN  … attempt=3 retry_in_secs=8
03:02:46.408 WARN  … attempt=4 retry_in_secs=16
03:03:02.416 WARN  … attempt=5 retry_in_secs=30      (cap reached)
   … attempts 6-13, every 30s …
03:07:32.455 INFO  dependency reachable after retrying  dependency=postgres attempt=14 elapsed_secs=301
03:07:32.461 INFO  routes mounted; service is ready  service=core-api
03:07:32.462 INFO  OMS consume loop started  group=oms-order-state fill_trigger=true
03:07:32.726 INFO  reconcile sweep complete  SweepStats { orders_seen: 6, updates_emitted: 6, … }
```

Throughout, the kubelet was reporting exactly what it should:

```
[event: pod trading/core-api-6bfbbc678d-4vzx6] Readiness probe failed: HTTP probe failed with statuscode: 503
```

Pod state during and after:

```
core-api-6bfbbc678d-4vzx6   0/1   Running       0   4m53s   ← mid-retry
core-api-6bfbbc678d-4vzx6   1/1   Running       0   5m29s   ← after the mount
core-api-f5665c955-rv2ll    1/1   Terminating   0   10h     ← previous pod, serving until then
```

**`elapsed_secs=301`** is twenty times the old 15s budget and nine times the
~33s liveness-probe kill window, with **`restarts=0`**. Under the code this
replaces, that pod would have been SIGKILLed (exit 137) or — with the shipped
15s budget — permanently degraded to health-only while reporting `1/1 Running`.

The rollout behaved as the spec predicted: the new pod joined the Service only
when its routes existed, and the old ReplicaSet's pod kept serving until then.

## gateway / redis — 375 seconds, and the nag

This one was staged. `kubectl scale deploy/redis --replicas=0`, then
`rollout restart deploy/gateway`, redis deliberately left down past five minutes
so the reminder path would fire.

```
03:08:53.834 INFO  service listening; health served while booting  service=gateway
03:09:23.110 WARN  dependency unreachable; retrying  dependency=redis attempt=4 retry_in_secs=16
             error="Connection refused (os error 111)"
03:09:39.113 WARN  … attempt=5 retry_in_secs=30
03:14:09.130 ERROR still waiting for dependency; routes are not mounted and this service is not ready
             dependency=redis waiting_secs=315
03:14:44      (redis scaled back to 1)
03:15:09.134 INFO  dependency reachable after retrying  dependency=redis attempt=16 elapsed_secs=375
03:15:09.134 INFO  gateway ws ENABLED
03:15:09.134 INFO  routes mounted; service is ready  service=gateway
```

At 67 seconds — already twice the old kill window — `0/1 Running`,
`restarts=0`. Served from the pod at that moment:

| request | before the mount | after the mount |
|---|---|---|
| `/healthz` | `200` | `200` |
| `/readyz` | `503` `{"status":"waiting_for_dependency","clock":{"state":"ok"…}}` | `200` `ready` |
| `/ws` | `503` `{"service":"gateway","status":"waiting_for_dependency"}` | `400` (websocket route, no upgrade header) |

**`/ws` answering 503 rather than 404 is the behavioural heart of this change.**
O-3 was mis-diagnosed for hours because an unmounted route is indistinguishable
from a route that does not exist; a 503 that names the reason is not.

`/metrics` on the waiting pod:

```
# HELP service_waiting_for_dependency 1 while a service is still waiting for a startup dependency
# TYPE service_waiting_for_dependency gauge
service_waiting_for_dependency{dependency="redis"} 1
```

…and on core-api after recovery, the same gauge cleared to `0`.

**This bears on the spec's open hypothesis.** The spec suspected `service_degraded`
had never appeared in `/metrics` at all, because `warn_degraded_forever` set it
*before* `health_router` installed the Prometheus recorder. The new gauge is set
after the recorder exists and is present in both states, which is consistent with
that diagnosis — but what is actually proven here is that the new ordering works,
not that the old one failed. The old path no longer exists to test.

## The order path, through a router that mounted late

The submission arm was assembled inside `boot`, five minutes after the process
started. It trades.

```
GET  /capabilities → {"submit_enabled":true,"admin_available":false,"mode":"paper"}
POST /orders {"instrument_id":"BTC-USD.X","side":"buy","order_type":"market",
              "qty":"0.0005","time_in_force":"gtc"}
  → 202 {"broker_order_id":"13710511-bec0-4575-8b1b-8a474c487d18",
         "client_order_id":"capy-47d7c592-3271-413b-8472-d65c6168ad7a","status":"submitted"}
GET  /positions → [{"instrument_id":"BTC-USD.X","qty":"0.00049875","avg_price":"63531.4"}]
POST /positions/BTC-USD.X/close
  → 202 {"broker_order_id":"bd7718c8-3f79-416e-9d54-318c9a3e65f7", …}
GET  /positions → []
```

Filled qty `0.00049875` against an ordered `0.0005` is the known 0.25% in-kind
fee shave on a crypto notional buy, not a discrepancy.

Driven through core-api directly with `Authorization: Bearer $BOT_SERVICE_TOKEN`
rather than a browser, because MCP Chrome has no `DISPLAY` in this environment.

**Account left flat**, confirmed against the broker rather than the ledger:

```
GET https://paper-api.alpaca.markets/v2/positions           → []
GET https://paper-api.alpaca.markets/v2/orders?status=open  → []
```

## An unplanned control group

`strategy-controller` connects to Postgres in `main` and is untouched by this
change. It met the identical fault at the identical moment:

| service | code path | outcome |
|---|---|---|
| core-api | `run_service_deferred` | `Running 0/1`, `restarts=0`, retrying, recovered in place at 301s |
| strategy-controller | connect in `main` | `CrashLoopBackOff`, 5 restarts, never recovered on its own |

## What broke the cluster, and why it is worth writing down

`deploy/k3d/bootstrap.sh` line 26:

```sh
POSTGRES_PASSWORD="${POSTGRES_PASSWORD:-$(openssl rand -hex 16)}"
```

`.env` does not define `POSTGRES_PASSWORD`, so **every run of `bootstrap.sh`
mints a new one** — while the `postgres` PV keeps the password its data
directory was initialised with. Re-running bootstrap against an existing cluster
therefore breaks authentication for every database-backed service at once. It
also rotates `BOT_SERVICE_TOKEN`, which is why `bot-runtime` sat in
`CrashLoopBackOff` with `core-api returned 401: unauthenticated` until a
`rollout restart`.

Repaired without destroying the ledger:

```sh
PW=$(kubectl -n trading get secret trading-secrets -o jsonpath='{.data.POSTGRES_PASSWORD}' | base64 -d)
kubectl -n trading exec deploy/postgres -- psql -U trading -d trading -c "ALTER USER trading PASSWORD '$PW'"
kubectl -n trading rollout restart deploy/strategy-controller deploy/bot-runtime
```

Both crashlooping pods came back `1/1` within seconds of the restart.

`tilt ci` exited **1** on this run. That exit was these crashloops, not the
change.

## Observed nuance, not fixed

A wrong password retries **forever**. `connect_until_ready` does not inspect the
error, so a credential failure is indistinguishable from a dependency that has
not arrived, and the service waits — unready, and logging the reason every 30
seconds — rather than crashlooping. That is a deliberate consequence of the
design: only migrations and malformed URLs fail boot. It is louder than what
core-api did before (permanent silent degrade behind `1/1 Running`) and quieter
than what strategy-controller does (crashloop). If that trade ever looks wrong,
the place to change it is the `Err` path in `boot`, not the retry loop.

## Not covered here

- The Dashboard was not opened in a browser (no `DISPLAY`). `/ws` mounting is
  proven at the HTTP layer (503 → 400) and by `gateway ws ENABLED`, not by
  seeing a live quote render.
- No live/real-money run. Paper only.
