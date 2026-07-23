# MCP Server — Design

**Status:** approved (design), pending spec review
**Date:** 2026-07-23
**Scope class:** new networked service, security-sensitive (order placement + auth)

## Goal

Expose the platform's read + (gated) action surface to an AI/MCP client over an
HTTP/SSE MCP server, so a client can **observe the platform, view the portfolio,
author strategies, and submit gated orders** — without ever bypassing the one
order path or the risk gate.

## Cardinal-rule stance

"No LLM output in the live order path" holds in spirit: the MCP server is
**deterministic plumbing with zero trading logic** — every action maps 1:1 to an
existing core-api endpoint, so the deterministic **risk gate executes every
order** identically to a human submission. What changes: an AI client can now
*initiate* gated orders. Mitigations: actions **off by default**, token-gated,
paper-default, and a mandatory security review.

## Architecture

- **New Rust service `services/mcp-server`** (NOT Python — platform rule). MCP
  over **HTTP/SSE** via the official Rust MCP SDK (`rmcp` — confirm exact
  crate/version + SSE transport support in the plan's Research & Reuse step;
  fall back to a hand-rolled JSON-RPC/SSE layer only if `rmcp` can't do SSE).
- **Thin translator:** each MCP tool → one core-api HTTP call (service-to-service
  with `BOT_SERVICE_TOKEN`), except market-data bars which read TimescaleDB
  directly via the shared `marketdata-store` crate. No business/trading logic in
  this service.
- Serves the shared runtime health (`/healthz`/`/readyz`/`/metrics`) like every
  other service; MCP endpoint on a separate path.

## Tool surface

### Read tools (always on)
| MCP tool | Source |
|---|---|
| `list_strategies(status?)` | `GET /strategies` |
| `get_strategy(id)` | `GET /strategies/{id}` |
| `list_promotions(id)` | `GET /strategies/{id}/promotions` |
| `get_portfolio` | `GET /positions` + `GET /account/equity` (merged: positions, equity, cash, buying_power, net P&L) |
| `list_positions` | `GET /positions` |
| `get_account` | `GET /account/equity` |
| `get_bars(instrument_id, span, from, to)` | Timescale `md_bars_1m` via `marketdata_store::fetch_bars` |
| `list_orders(status?)` | **new** `GET /orders` on core-api (from `oms_orders`) |
| `get_portfolio_history(period?)` | **new** `GET /account/portfolio-history` on core-api (proxies Alpaca portfolio history; vendor call stays in core-api) |

### Action tools (GATED — `MCP_ACTIONS_ENABLED`, default false)
| MCP tool | Source |
|---|---|
| `submit_order(order)` | `POST /orders` — full risk gate, one path |
| `close_position(instrument_id)` | `POST /positions/{id}/close` — side-aware cover |
| `cancel_all_orders` | `POST /admin/orders/cancel-all` |
| `flatten_all` | `POST /admin/positions/flatten-all` |

`submit_order` takes the exact `OrderRequest` shape (decimal-string money/qty)
and returns core-api's response verbatim (202 + broker_order_id, or 422 with
violations, or 502) — the MCP client sees the real gate verdict.

## Safety rails (non-negotiable)
1. **Actions OFF by default** — `MCP_ACTIONS_ENABLED` (default false); action tools
   are not registered/advertised unless armed (matches `SUBMIT_ENABLED` /
   `AGENT_SUBMIT_ENABLED` confirm-before-arming).
2. **Risk gate always executes** — the MCP server can't bypass it; no order logic
   lives here.
3. **Two-layer auth:** MCP HTTP/SSE endpoint requires a bearer `MCP_API_TOKEN`
   (reject unauthenticated); the server authenticates to core-api with
   `BOT_SERVICE_TOKEN`. Both from env/secrets, never code.
4. **Paper default** — live only via values-file promotion (core-api's own gate).
5. **Security review folded into the build** (order placement + auth + networked
   surface = mandatory `security-reviewer` pass).

## New core-api endpoints (small, additive)
- `GET /orders` — list from `oms_orders` (order_id, instrument, side, status,
  filled_qty, avg_fill_px, ...), optional `status` filter. Behind the same
  `require_auth` as the other protected routes.
- `GET /account/portfolio-history` — proxy Alpaca `/v2/account/portfolio/history`
  (vendor call stays in core-api). Behind `require_auth`.

## Decisions
1. Transport HTTP/SSE; `rmcp` SDK (confirm in plan).
2. Actions gated off by default; read tools always on.
3. Bars read Timescale directly (shared crate); all other tools go through
   core-api (single source of truth + auth + vendor-call boundary preserved).
4. MCP endpoint auth = bearer token; service→core-api = `BOT_SERVICE_TOKEN`.
5. No new contracts/topics; no proto/schema change (uses existing HTTP shapes).

## Testing
- Unit: tool→request mapping (each MCP tool builds the correct core-api request /
  Timescale query); action tools absent when `MCP_ACTIONS_ENABLED=false`.
- Auth: unauthenticated MCP call rejected; missing `BOT_SERVICE_TOKEN` fails
  closed.
- Integration (gated): against a running core-api, a read tool returns real data;
  `submit_order` round-trips a 202/422 verdict.
- Security review before merge.

## Rollout / risk
- Additive: a brand-new service; nothing existing changes except two additive
  core-api GET endpoints. Ships read-only by default.
- Executed via SDD (implementer + review per slice; **security-reviewer** on the
  auth + action slices; whole-branch review).
