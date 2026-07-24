# mcp-server

A thin, deterministic MCP (Model Context Protocol) translator that exposes the
platform's read and gated-action surface over Streamable-HTTP. It carries
**zero trading logic**: every tool is a 1:1 forward to a core-api endpoint, so
the deterministic risk gate always runs in core-api — never here. This lets an
MCP client (e.g. an LLM assistant) inspect strategies/positions/orders and, if
armed, place or cancel orders, without ever bypassing the platform's one order
path (gateway/API → OMS → risk engine → Alpaca).

## Tools

**Read tools (always on):**

| Tool | Forwards to |
|---|---|
| `list_strategies` | `GET` strategies |
| `get_strategy` | `GET` strategy by id |
| `list_promotions` | `GET` promotions |
| `get_portfolio` | merges positions + account equity |
| `list_positions` | `GET` positions |
| `get_account` | `GET` account |
| `get_bars` | reads `md_bars_1m` from TimescaleDB (`MARKETDATA_DB`) |
| `list_orders` | `GET` orders |
| `get_portfolio_history` | `GET` portfolio history |

**Action tools (gated by `MCP_ACTIONS_ENABLED`, default `false`):**

| Tool | Forwards to |
|---|---|
| `submit_order` | `POST` order (core-api risk gate runs as normal) |
| `close_position` | close a position |
| `cancel_all_orders` | cancel all open orders |
| `flatten_all` | flatten every open position |

Every action tool is a direct forward to the same core-api endpoint a human
or a bot would hit — there is no separate code path, so the risk engine and
broker-side bracket/OCO protection apply identically regardless of who
initiated the order.

## Configuration

| Env var | Required | Notes |
|---|---|---|
| `CORE_API_URL` | yes (default `http://localhost:8080`) | in-cluster: `http://core-api:8080` |
| `MCP_ACTIONS_ENABLED` | no (default `false`) | arms the 4 action tools; a values-file promotion, never a code branch |
| `MCP_API_TOKEN` | yes to serve `/mcp` | bearer required by clients calling this service; unset ⇒ health-only |
| `BOT_SERVICE_TOKEN` | yes to serve `/mcp` | bearer this service sends to core-api; unset ⇒ health-only |
| `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `MARKETDATA_DB` | yes for `get_bars` | TimescaleDB connection for the bars tool; best-effort — if unreachable at boot, `get_bars` errors but the rest of the service still serves |

## Auth model

- `/mcp` requires `Authorization: Bearer $MCP_API_TOKEN`, checked with a
  constant-time compare (`common::ct::ct_eq`). Missing or wrong token ⇒ `401`.
- This service in turn calls core-api with `Authorization: Bearer
  $BOT_SERVICE_TOKEN`.
- If either token is unset at boot, `/mcp` is not mounted at all — the
  process still serves `/healthz`, `/readyz`, and `/metrics` (fail closed,
  never fail open).
- `/healthz`, `/readyz`, `/metrics` are unauthenticated by design (standard
  across every service in this platform).

## Safety posture

- **Actions are off by default.** `MCP_ACTIONS_ENABLED=false` in the base k8s
  manifest; arming it is a values-file promotion in a higher overlay, never a
  code change.
- **Paper is the default** across the whole platform; live is a values-file
  promotion with live credentials only in the live AWS account — this service
  inherits that posture, it does not have its own paper/live switch.
- **The deterministic risk gate always runs in core-api.** This service never
  makes a trading decision or bypasses risk checks; it only translates MCP
  tool calls into the exact same core-api calls a human or bot would make.

## Deployment notes

`mcp-server` is deployed like the other services (`deploy/k8s/base/services.yaml`):
a single `http` port (8080) serves `/mcp`, `/healthz`, `/readyz`, and
`/metrics`; config comes from the shared `trading-config` ConfigMap plus
`trading-secrets` Secret (`envFrom`, never a literal in the manifest).
`MCP_API_TOKEN` and `BOT_SERVICE_TOKEN` must exist as keys in the
`trading-secrets` Secret for `/mcp` to activate — add the `MCP_API_TOKEN` key
alongside the existing `BOT_SERVICE_TOKEN` key the other services already
use (same Secret, same mechanism, no new Secret resource).

**Known follow-ups (do not ship past them without addressing):**

- **`allowed_hosts` will 403 real traffic once this service is fronted by a
  Service DNS name or ingress host.** The current code uses
  `StreamableHttpServerConfig::default()`, whose `allowed_hosts` only permits
  `localhost` / `127.0.0.1` / `::1`. Before routing real in-cluster or
  external traffic to `mcp-server` (e.g. via the `mcp-server` Service DNS
  name or an ingress host), the config must be changed to explicitly allow
  that real host. **Never call `.disable_allowed_hosts()`** to work around
  this — that reopens the service to DNS-rebinding attacks. This requires a
  code/config change and is out of scope for this task.
- **`/mcp` has no rate limiting yet.** A future task should add one before
  this service is exposed beyond trusted in-cluster callers.
