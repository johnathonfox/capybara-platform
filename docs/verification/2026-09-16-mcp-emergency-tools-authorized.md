# MCP `cancel_all_orders` / `flatten_all` reach core-api (#98) — verified locally 2026-09-16

mcp-server calls `POST /admin/orders/cancel-all` and
`POST /admin/positions/flatten-all` with `BOT_SERVICE_TOKEN`. `require_auth`
admits that token as role `service`, and `require_admin` refused that role. So
with `MCP_ACTIONS_ENABLED=true` both tools were listed and always answered
`forbidden`.

Those two routes now sit behind `guard::require_admin_or_service`.
`/admin/panic` is not an MCP tool, so it stays behind `require_admin`. The
service principal already reaches `POST /positions/{id}/close` and
`/positions/{id}/cancel-orders` for any instrument, so this grants no new
capability.

## Local chain: real binaries, stub broker

Setup:
- Real `mcp-server` (`MCP_ACTIONS_ENABLED=true`) calls a real `core-api` with
  `AUTH_ENABLED=true` and `SUBMIT_ENABLED=true`.
- Both Alpaca base URLs point at a Python stub on `127.0.0.1:55591` that logs
  every request. Keys are fake, so nothing can reach Alpaca.
- Postgres is a throwaway (`g1-pg`, port 55501).
- The tools are driven over MCP streamable-HTTP JSON-RPC: `initialize`, then
  `tools/list`, then `tools/call`.

The `core-api` binaries were built in a worktree-local target. The md5s differ:
`c793e6df…` for main and `a72d5fe6…` for the fix.

| step | `origin/main` core-api | this branch |
|---|---|---|
| `tools/list` | `cancel_all_orders`, `flatten_all`, `submit_order` advertised | same |
| `tools/call cancel_all_orders` | `{"status":403,"body":{"error":"forbidden"}}` | summary `{"canceled":[],"errors":[],…}` |
| `tools/call flatten_all` | `{"status":403,"body":{"error":"forbidden"}}` | summary `{"flattened":[],"errors":[],…}` |
| service bearer → `POST /admin/panic` | 403 | **403** (unchanged) |
| broker stub saw | nothing | `DELETE /v2/orders` ×1 |
| `admin_actions` | no rows | `cancel_all`, `flatten_all` |

## Review follow-up: the sweeps no longer overlap

Before this fix, overlapping emergency sweeps were possible:
- Every `flatten_one` minted a fresh `client_order_id`: `admin/flatten.rs`
  calls `submit_order(st, close_req, None)`, and `submit/http.rs`
  `supplied_id.unwrap_or_else(order::new_client_order_id)`. So the broker could
  not dedupe two covers.
- Nothing serialized cancel-all or flatten-all.
- Two overlapping flatten-alls read the same ledger and could each size a cover
  from the broker before either landed. A short covered twice ends up long with
  no protection, which is B4-C1 reached by overlap.

Fix:
- panic, cancel-all and flatten-all now share ONE in-flight guard (`PanicGuard`).
- An overlapping call gets 409: `sweep_in_progress` for cancel-all and
  flatten-all, `panic_in_progress` for panic, unchanged for the web UI.
- cancel-all and flatten-all now run detached, as panic already did. A caller
  that times out and retries, which is what an MCP client does, therefore gets
  409 instead of a second sweep.

`admin_http_it`, against a stub broker that holds the position read open:

| test | before | after |
|---|---|---|
| `a_second_emergency_sweep_while_one_is_running_is_refused_and_does_nothing` | FAILED: second flatten-all `200`, and it reached the broker | flatten-all, cancel-all and panic all 409; 1 position read, 0 cancels; admitted again after release |
| `a_timed_out_flatten_keeps_running_and_its_retry_is_refused` | FAILED: retry `200` | retry 409 while the detached sweep holds the guard; freed once it ends |

Audit: mcp-server now sends `x-capybara-caller: mcp-server`. core-api records it
only for a service principal, only as a short lowercase slug, and only in the
audit string; it grants nothing. The rerun local chain wrote
`cancel_all|bot-runtime (caller: mcp-server)` and
`flatten_all|bot-runtime (caller: mcp-server)`.

### flatten-all takes the #79 instrument lock

Why panic was covered and flatten-all was not: both call
`flatten::flatten_one`. The lock was taken one level up, in `panic::panic_one`,
before its `scoped_cancel` + `flatten_one`. `flatten::flatten_all` called
`flatten_one` directly with no lock.

The lock step is now `panic::emergency_instrument_lock`:
- It uses the same wait (`PANIC_INSTRUMENT_LOCK_WAIT_MS`, 3s) and still proceeds
  unlocked after that wait, as panic did.
- `panic_one` and `flatten_all` both take it around each instrument.
- It is not taken inside `flatten_one`. The advisory lock sits on its own
  transaction and is not re-entrant across connections, and panic already calls
  `flatten_one` while holding it.

`flatten_all_waits_for_the_instrument_lock_before_reading_the_broker` holds
`protect::db::lock_instrument("AAPL.US")` and seeds an AAPL short.
- Before the fix it FAILED: flatten-all read the broker position with the lock
  held (`left: 1 right: 0`).
- After the fix there are 0 reads while the lock is held and 1 read once it is
  released.

## Tests

- `tests/admin_http_it.rs` drives the real `admin::router` against a counting
  stub broker.
  - `the_service_principal_can_cancel_all_orders` and
    `the_service_principal_can_flatten_all_positions` fail on main with
    `left: 403 right: 200`.
  - `panic_stays_admin_only_and_a_non_admin_human_is_still_refused` passes
    before and after.
- Unit tests in `admin::guard`:
  - `the_service_role_is_forbidden_by_require_admin`
  - `require_admin_or_service_admits_exactly_those_two_roles`

## Live paper run: still owed

Not run. Other work shared the paper account while this was verified, and both
calls are account-wide. **Cancel-all also cancels the broker-held protective
legs of every other position on the account, including those of the armed k3d
bots.** Run it only when nothing else holds positions or orders there.

Recipe:
1. Build a local `core-api` from this branch and run it with `.env` paper keys:
   - `SUBMIT_ENABLED=true`, `RECONCILE_ENABLED=true`, `AUTH_ENABLED=true`
   - `BOT_SERVICE_TOKEN=<local>`
   - a plain `docker run` Postgres
2. Run `mcp-server` with `MCP_ACTIONS_ENABLED=true`, `MCP_API_TOKEN=<local>`,
   and the same `BOT_SERVICE_TOKEN`.
3. Confirm the account starts flat: `GET /v2/orders?status=open` and
   `GET /v2/positions` both return `[]`.
4. Test cancel-all:
   1. Place a resting crypto limit far below market through core-api:
      `BTC-USD.X buy limit qty=0.0004 limit_price=<~50% of mid> gtc`.
   2. Confirm it is `new` at the broker.
   3. Call MCP `tools/call cancel_all_orders`.
   4. Expect `canceled` to name that `broker_order_id`, and
      `GET /v2/orders?status=open` to return `[]`.
5. Test flatten-all:
   1. Buy `BTC-USD.X` market `qty=0.0004` through core-api (Alpaca's $10 crypto
      minimum).
   2. Wait for the fill to land in `oms_orders` via reconcile.
   3. Call MCP `tools/call flatten_all`.
   4. Expect `flattened` to name `BTC-USD.X` with `status: submitted`, and
      `GET /v2/positions` to return `[]`. Fee dust may remain, per B5-BL9.
6. Leave the account flat (0 open orders, 0 positions) and record the ids here.
