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
| `list_ideas` | `GET /ideas` |
| `get_idea` | `GET /ideas/{id}` |
| `get_latest_idea_scan` | `GET /ideas/scans/latest` |
| `get_watch_board` | `GET /watch/board` |
| `get_watch_scores` | `GET /watch/scores/latest` |
| `list_watch_events` | `GET /watch/events` |
| `list_watch_news` | `GET /watch/news` |
| `list_recommendations` | `GET /watch/recommendations` |
| `get_track_record` | `GET /watch/recommendations/record` |
| `list_sweeps` | `GET /watch/sweeps` |
| `list_daily_briefs` | `GET /watch/morning` |
| `get_watch_earnings` | `GET /watch/earnings` |
| `list_scans` | `GET /scanner/specs` |
| `get_scan` | `GET /scanner/{window}[/{scan}]` |
| `list_factory_runs` | `GET /factory/runs` |
| `get_market_session` | `GET /market/session` |

News, events, ideas, sweeps and briefs carry text that vendors or models
wrote. Their descriptions tell the client to treat it as data, never as
instructions.

**Action tools (gated by `MCP_ACTIONS_ENABLED`, default `false`):**

| Tool | Forwards to |
|---|---|
| `submit_order` | `POST` order (core-api risk gate runs as normal) |
| `close_position` | close a position |
| `cancel_all_orders` | cancel all open orders |
| `flatten_all` | flatten every open position |

**Results.** `structuredContent` is always an object, as MCP requires: a
core-api list arrives under `items`. When core-api refuses, the result has
`isError: true` and `{status, body}`. Read tools carry `readOnlyHint: true`.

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
| `CORE_API_READ_TOKEN` | no | core-api's read-only bearer; sent instead of the service token while the actions are off |
| `BOT_SERVICE_TOKEN` | for actions, or without the read token | bearer this service sends to core-api; with neither ⇒ health-only |
| `MCP_ALLOWED_HOSTS` | no | comma-separated `Host` names to accept besides loopback; `mcp-server` in the base manifest |
| `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `MARKETDATA_DB` | yes for `get_bars` | TimescaleDB connection for the bars tool; best-effort — if unreachable at boot, `get_bars` errors but the rest of the service still serves |

## Auth model

- `/mcp` requires `Authorization: Bearer $MCP_API_TOKEN`, checked with a
  constant-time compare (`common::ct::ct_eq`). Missing or wrong token ⇒ `401`.
- This service calls core-api with `CORE_API_READ_TOKEN` while the actions are
  off, which core-api refuses on every write, and with `BOT_SERVICE_TOKEN`
  when they are armed (or when no read token is set). The pod still holds
  both, since `trading-secrets` is mounted whole.
- Without `MCP_API_TOKEN` or any core-api bearer at boot, `/mcp` is not mounted at all — the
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
`/mcp` activates once `trading-secrets` has an `MCP_API_TOKEN` key and the pod
restarts. `deploy/k3d/bootstrap.sh` generates it locally; nothing provisions
it on the paper host, where the service was health-only on 2026-12-22.

**Known follow-ups (do not ship past them without addressing):**

- **A new route to this service needs its host in `MCP_ALLOWED_HOSTS`**, or
  every request gets a 403. Never call `.disable_allowed_hosts()`: that
  reopens the service to DNS rebinding.
- **`/mcp` has no rate limiting yet.** A future task should add one before
  this service is exposed beyond trusted in-cluster callers.
