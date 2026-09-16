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

## Live paper run — done 2026-09-16 19:24–19:26 ET

This run had exclusive use of the Alpaca paper account.

**Chain:** real `mcp-server` → real `core-api` → **Alpaca paper**.
- `core-api` ran with auth and the submission arm on. Reconcile was on for the
  tip run (5 s interval, 120 s lookback), with `REST_MIN_INTERVAL_MS=1500`.
- Throwaway `g1-pg` Postgres and `g1-rp` Redpanda.
- Binaries built in a worktree-local target:
  - tip `dfe7113`: `core-api` md5 `63bf10fe…`, which contains the new
    `emergency sweep proceeding without the instrument lock` string.
  - main: `c793e6df…`.
- Driver: `live147.py`, kept in the session scratchpad and not committed. It
  reads the broker before each cancel-all and flatten-all, and stops on any
  position or order it did not create. It never stopped.

**Before, origin/main `core-api`** (broker flat before and after):

| call | result |
|---|---|
| MCP `cancel_all_orders` | `{"status":403,"body":{"error":"forbidden"}}` |
| MCP `flatten_all` | `{"status":403,"body":{"error":"forbidden"}}` |
| service bearer `POST /admin/panic` | 403 |

**After, branch tip `dfe7113`:**

1. **cancel_all removes a resting order.**
   - Broker read before: 0 positions, 1 open order, this run's own.
   - `POST /orders` placed `BTC-USD.X` buy limit 0.0004 @ 38010 (bid 76021.66),
     gtc: 202, broker `84c9c52e-cdb7-4a8c-a627-0f6cb6e66d2a`, status `new`.
   - MCP `cancel_all_orders` returned `canceled: [{"broker_order_id":"84c9c52e…","status":"canceled"}]`, `errors: []`.
   - Broker afterwards: order `canceled`, 0 open orders.
2. **flatten_all closes a position.**
   - Market buy 0.0004, broker `7148aa0b-97b0-4034-9929-e44a95359cc4`, filled
     at 76045. The broker holds `BTCUSD` 0.000399 (fee-shaved).
   - Ledger: `BTC-USD.X=0.0004`, the only non-zero net.
   - Broker read before: that position only, 0 open orders.
   - MCP `flatten_all` returned `flattened: [{"instrument_id":"BTC-USD.X","qty":"0.000399","status":"submitted","broker_order_id":"bac204df-3061-489a-8cef-3a9a78ede10a"}]`.
   - Sell filled at 75985.19. Broker afterwards: 0 positions.
3. **An overlapping flatten_all is refused.**
   - A second MCP `flatten_all` was fired 1.0 s after the first, on its own MCP
     session. It returned at 19:25:40 while the first ran until 19:25:50.
   - Response: `{"status":409,"body":{"code":"sweep_in_progress","error":"an emergency sweep (panic, cancel-all or flatten-all) has been running for 1s; this request did NOTHING. …"}}`.
   - The broker's full order list since 23:20Z shows exactly three orders: the
     cancelled limit, the buy, and one sell. There was no second close.
   - Staging this was safe: the position was a crypto long. Crypto is not
     shortable, and a second sell would have met a reserved balance.
4. **The audit names the caller.** `admin_actions` shows
   `cancel_all | bot-runtime (caller: mcp-server)` and
   `flatten_all | bot-runtime (caller: mcp-server)`. There is no row for the
   refused call.
5. **Panic is still admin-only.** A service bearer `POST /admin/panic` got 403.

**The account was left flat.** Final broker read at 19:26 ET: `positions: []`
and `open orders: []`. No cleanup was needed; the flatten itself closed the
position. The `core-api` log shows only expected WARNs: no Redis or marketdata
here, plus one ledger/broker divergence WARN for the fee-shave dust (B5-BL9).
