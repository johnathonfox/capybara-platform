# O-3a — serve `/healthz` before connecting, and mount the router late

**Date:** 2026-08-12
**Backlog item:** `O-3a` (the architectural residue of `O-3`)
**Touches:** `crates/common` (`server`, `startup`, new `deferred`), `services/core-api/src/main.rs`, `services/gateway/src/main.rs`

## The problem

`O-3` stopped a boot race from costing a process its whole life: core-api and the
gateway now retry a failed dependency connect instead of degrading on the first
failure. But the retry runs *before* `common::run_service`, so **nothing is
serving `/healthz` while it retries**. The kubelet kills the container about 33
seconds after start (`initialDelaySeconds: 3` + `periodSeconds: 10` ×
`failureThreshold: 3`), which is why the budget is 15 seconds — a value borrowed
from a probe rather than chosen. A 120s budget was tried first and got the
gateway SIGKILLed (exit 137), which is worse than the instant degrade it
replaced.

So a dependency slower than 15 seconds still degrades the process permanently,
and recovering still costs a human running `kubectl rollout restart`. The residue
is bounded and no longer silent, but it is still there.

The fix is to invert the order: **bind the listener and serve health first, then
connect.** Once the probe is satisfied for the whole retry, the budget stops
being borrowed from anything — and because the router can then be swapped in
after the fact, "degraded for the life of the process" stops being a state this
platform has to have.

## What changes

### 1. `common::deferred::BootGate` (new module)

One small type owning the swap:

```rust
pub struct BootGate { phase: RwLock<Phase> }   // Phase = Booting | Mounted(Router) | Failed

impl BootGate {
    pub fn booting() -> Arc<Self>;
    pub fn ready() -> Arc<Self>;              // for the non-deferred callers
    pub fn fallback(self: &Arc<Self>) -> Router;
    pub fn mount(&self, routes: Router);
    pub fn fail(&self);
    pub fn is_mounted(&self) -> bool;
}
```

`fallback()` returns a `Router` whose fallback handler takes the whole
`Request<Body>`, and on each request either delegates to the mounted router
(`Router<()>` implements `Service<Request<B>>` in axum 0.8.9, so this is
`router.clone().oneshot(req)`) or answers `503` with a JSON status body. The
guard is dropped before the delegate is awaited; the phase is only ever read
under a `std::sync::RwLock`, never held across an `await`.

Phase transitions are one-way out of `Booting`, and `run_service_deferred` makes
exactly one of them exactly once.

Because the gate touches no metrics and no sockets, its behaviour is unit
testable without the once-per-process Prometheus recorder.

### 2. `common::server::run_service_deferred`

```rust
pub async fn run_service_deferred<F, Fut>(service: &'static str, boot: F) -> anyhow::Result<()>
where F: FnOnce() -> Fut + Send + 'static,
      Fut: Future<Output = anyhow::Result<Router>> + Send + 'static;
```

In order: `telemetry::init()` → `health_router(service)` (which installs the
Prometheus recorder and spawns the clock monitor) → merge `gate.fallback()` →
**bind the listener** → `tokio::spawn(boot)` → serve. The bind precedes the
spawn, which is the entire point of the item.

`run`, `run_service` and `health_router` keep today's signatures and behaviour.
`health_router` internally passes `BootGate::ready()`, so web-ui and the six
services that do not wait on a dependency are unaffected.

`/readyz` gains the gate: it reports `waiting_for_dependency` (503) while
`Booting`, `boot_failed` (503) when `Failed`, and otherwise falls through to
today's clock-skew check. Liveness is unchanged — `/healthz` is 200 from the
moment the port answers, which is what makes the retry survivable.

### 3. `common::startup::connect_until_ready`

`connect_with_retry` loses its budget and its `Option`:

```rust
pub async fn connect_until_ready<T, E, F, Fut>(dependency: &str, connect: F) -> T
```

Same backoff (1s, 2s, 4s … capped at 30s), no deadline. It logs each failure,
and every 5 minutes repeats a `still waiting for <dependency>` warning while a
`service_waiting_for_dependency{dependency}` gauge is set to 1 (cleared to 0 on
success). Redis returning at minute 12 mounts `/ws` at minute 12, in the same
container, with `restarts=0`.

`BUDGET` is deleted, and with it `budget_fits_inside_the_liveness_probe_window`.
That test pinned a coupling this change removes; deleting it quietly would be
wrong, so it is **replaced** by a test asserting the property that makes the
coupling unnecessary — `/healthz` answers 200 while boot is still pending.

`warn_degraded_forever` moves out of `startup` and becomes the boot-failed nag
inside `common::deferred`, driven by `run_service_deferred` rather than by
callers. A caller can no longer degrade without nagging, and the nag now carries
the actual error instead of a static string. One 5-minute `NAG_INTERVAL` serves
both nags.

### Three outcomes, three distinguishable states

| Outcome | Process | `/healthz` | `/readyz` | Recovery |
|---|---|---|---|---|
| Dependency answers (at any time) | routes mount | 200 | 200 | none needed |
| Still waiting | up, retrying, nagging | 200 | 503 `waiting_for_dependency` | none needed |
| `boot` returned `Err` | up, health-only, nagging | 200 | 503 `boot_failed` | restart |

## Callers

**gateway.** `redis::Client::open` stays in `main` and `?`s — a malformed URL is
a configuration error, and waiting does not repair it. Everything from
`get_multiplexed_async_connection` onward (the three ingest loops, `WsState`,
`ws_route`) moves into `boot`.

**core-api.** `main` keeps telemetry, env reads, `SubmitConfig` /
`ReconcileConfig` / `AuthConfig` parsing, and the hoisted registry + producer +
`TradingClient`, then calls `run_service_deferred`. `boot` does
`connect_until_ready("postgres", …)` → migrations (`Err` on failure) → the
existing router assembly, returned as `Ok(extra)`.

Inside `boot` the pool always exists, so every `Option<PgPool>` match in that
file collapses. The bulk of the core-api diff is deletion: the "no DB" arm of
each router block, and the `(true, None)` auth arm that produced the
`404`-where-a-`401`-belongs login symptom in the first place. The router assembly
itself is moved verbatim into `build_routes(...)`, with the submission arm split
into its own function — this is the order path, and the assembly is not the place
to be clever while changing something else.

## Deliberate behaviour changes

- **Config errors crash; late dependencies do not.** A malformed redis URL now
  exits non-zero instead of serving health-only forever. `Registry::load_default()`
  and `bus::Producer::connect()` are hoisted above the bind so they keep exiting
  non-zero too — they are constructed whenever submit or reconcile is configured,
  without waiting to learn whether the DB is up. Same crash as today, one step
  earlier, on a static input.
- **An unready pod leaves the Service.** Traefik answers 503 rather than routing
  to a process whose app routes are not mounted. `POST /auth/login` during boot
  returns 503, not a 404 that reads as "invalid username, password, or code".
- **A rollout now blocks honestly.** With readiness gated on the mount,
  `kubectl rollout status` waits while the dependency is down and the old
  ReplicaSet keeps serving, instead of quietly succeeding into a useless pod.
  `tilt ci` inherits this.
- **Health routes shadow rather than conflict.** `run_service` merges `extra`
  into the health router, so a duplicate route panics at boot; deferred routes
  are delegated to instead, so a mounted `/metrics` would be silently shadowed.
  No caller defines one today.

## Expected side effect, to be confirmed rather than claimed

`warn_degraded_forever` sets `service_degraded` **before** `run_service` installs
the Prometheus recorder, so that gauge is very likely being dropped to the noop
recorder and has never appeared in `/metrics`. The new ordering fixes this
structurally — boot runs after `health_router`. This is a hypothesis until the
live run shows `service_waiting_for_dependency` present in `/metrics`; it does
not go in the backlog entry as a finding until then.

## What does not change

`run`, `run_service`, `health_router`, and web-ui's direct use of it. The six
services that boot health-only from **absent config** (feed-handlers without
Alpaca keys, mcp-server without its tokens, bot-runtime without a spec path) are
untouched — a credential that was never supplied does not arrive by waiting.
Migration failure still degrades rather than crashing.

## Testing

**`deferred.rs` (no recorder needed):** 503 while `Booting`; delegation once
`Mounted`; a path the mounted router does not have still 404s (delegation does
not turn a 404 into a 503); `Failed` stays 503; `is_mounted()` matches the phase.

**`server.rs` (extends the single recorder-bound test):** with boot pending,
`/healthz` 200, `/readyz` 503 `waiting_for_dependency`, an app route 503; after
mount, `/readyz` 200 and the app route 200.

**`crates/common/tests/deferred_boot_it.rs` (new integration binary — the
important one):** bind a port, release it, set `BIND_ADDR`, call
`run_service_deferred` with a boot future held open on a channel, then speak raw
HTTP/1.1 over a `TcpStream` and assert `/healthz` returns 200 **while boot is
still pending**; release the channel and assert the app route becomes 200. This
is the test that fails if anyone reorders the bind after the boot — the
router-level tests above would all still pass in that case. Raw sockets rather
than a new dev-dependency.

**`startup.rs`:** a dependency arriving 5 virtual minutes late is still caught
(paused clock); a dependency that never arrives is still being retried after 10
virtual minutes, because there is no budget left for the loop to quit at;
backoff still caps at 30s. The
`test-util` dev-dependency comment is rewritten — it currently explains a
two-minute give-up that no longer exists.

**What the tests do not prove:** that the whole thing survives a real kubelet.
Only the live run does that.

## Live verification (mandatory, standing authorization)

On k3d, per service:

1. Scale the dependency to 0; `rollout restart` the service.
2. Watch past 60s: `Running`, `0/1`, `restarts=0` — the window that used to
   produce exit 137. Confirm the retry warnings and, after five minutes, the nag.
3. Confirm `/metrics` carries `service_waiting_for_dependency`.
4. Scale the dependency back. Confirm the **same** container logs
   `dependency reachable after retrying`, mounts its routes, and goes `1/1` with
   `restarts=0`.
5. core-api only: log in through the browser and run a paper crypto buy and
   close through the newly-mounted router — a late mount must produce a working
   order path, not merely a listening one. Leave the account flat and say so.

Gateway: same drill with redis, ending in live quotes on the Dashboard.

## Docs and memory

`docs/BACKLOG.md` closes `O-3a` with the verification record. The `startup.rs`
module docs describing the probe coupling are rewritten rather than left
contradicting the code. The memory
`startup-retry-is-bounded-by-the-liveness-probe` is superseded — its body **and**
its `MEMORY.md` index line are corrected in the same edit, because the index line
is what loads.
