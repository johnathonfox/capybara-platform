# A promotion against the active version is refused (#97) — verified 2026-09-16

`POST /strategies/{id}/versions/{v}/promotion` used to gate and record any
version, including the one `strategy_active_versions` points at. A `Fail`
(submitted, or core-api's own backtest over a window that moved with the clock)
flipped `strategies.status` to rejected while the pointer stayed. bot-runtime
and strategy-controller read the pointer as "approved", so the version kept
trading as rejected. An admin could not re-activate it either, because
activation needs `approved` and returns 409.

Now the promotion is refused with **409** `version N of ID is active; deactivate
it before promoting it again`, and nothing is written. The handler checks before
spending a backtest. `db::record_promotion` checks again under the per-id
advisory lock that `activate` also takes, so an activation that lands while the
backtest runs is still caught.

Throwaway `timescale/timescaledb:latest-pg16` (`g1-pg`, port 55501), driving the
real `strategy_registry::router` via tower oneshot:

| code | `promoting_the_active_version_is_refused_and_changes_nothing` | row left behind |
|---|---|---|
| `origin/main` (62e0b84) | **FAILED**, `left: 200 right: 409` | `status=2` (rejected), `active_version=1`, 1 promotion row |
| this branch | ok | `status=1` (approved), pointer unchanged, 0 promotion rows |

`record_promotion_refuses_the_active_version_and_writes_nothing` (DB layer, the
lock-held check) also passes. It shows that an inactive sibling version of the
same id is still gated normally (`Recorded(Rejected)`).

Full `strategy_registry_http_it` (19) and `strategy_registry_db_it` (11) pass
with `--ignored --test-threads=1`.

No broker or account state is involved, and nothing was deployed.
