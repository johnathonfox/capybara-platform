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

Note: the audit rows name the actor `bot-runtime`. `require_auth` gives that
username to every holder of `BOT_SERVICE_TOKEN`, and bot-runtime, agent-runner
and mcp-server all hold it. That is how the token has always behaved, not
something this change introduced, but it means the audit cannot tell an MCP
flatten from a bot's.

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
