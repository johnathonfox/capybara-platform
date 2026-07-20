# Phase 2 — Emergency Controls — Design

**Status:** approved (brainstorming), ready for implementation plan.
**Branch:** `phase-2-emergency` (stacked on `phase-2-web`).
**Depends on:** C (risk engine), D (submission arm / `TradingClient` / close sizing),
F (auth `require_auth` + `role`). Closes out the Phase 2 seed bullet "Emergency
controls: cancel-all + flatten-all, admin-gated."

## Goal

Give an admin an un-blockable way to get flat: cancel every open order and
liquidate every position, on demand, without the pre-trade risk engine ever
refusing an exit.

## Non-negotiable constraints (inherited)

- **One order path (principle #2).** Flatten closes flow gateway/HTTP → OMS
  write-ahead → risk → paced Alpaca, exactly like D. Emergency mode relaxes
  *which validators run*, never *the path*. No direct-to-broker liquidation.
- **Money is never a float.** Sizes/prices are decimal strings on the wire,
  `rust_decimal` in code.
- **Broker-side truth.** Flatten sizing reuses D's `min(ledger_net, broker
  qty_available)`; crypto closes use GTC (DAY rejected). The broker stream (A) +
  reconciliation (E) project the resulting fills back into our state.
- **Auth.** Every admin endpoint sits behind F's `require_auth` PLUS a new
  `require_admin` (role check). CSRF applies (unsafe methods).
- **No secrets in code/logs.**

## Endpoints (all admin-gated, unsafe methods → CSRF enforced)

| Method | Path | Effect |
|---|---|---|
| POST | `/admin/orders/cancel-all` | Cancel every open broker order. |
| POST | `/admin/positions/flatten-all` | Market-close every non-zero net position, on-path, emergency mode. |
| POST | `/admin/panic` | `cancel-all` then `flatten-all`, in that order. |

All three return **`200` with a summary** even on partial failure:
```json
{ "canceled":  [{"broker_order_id":"...","status":"canceled"}, ...],
  "flattened": [{"instrument_id":"BTC-USD.X","qty":"0.030","status":"submitted","broker_order_id":"..."}, ...],
  "errors":    [{"scope":"flatten","instrument_id":"AAPL.US","error":"..."}] }
```
Rationale: in a panic the operator must see exactly what happened; a 500 that
hides which legs closed is worse than a best-effort report. Handlers never abort
the whole sweep on one leg's failure — they collect the error and continue.

Idempotent by construction: cancel of an already-terminal order is a broker
no-op; flatten of an already-flat book submits nothing. Re-running `/admin/panic`
when flat/cancelled returns empty `canceled`/`flattened`.

## Admin gate

`require_admin`: an axum `from_fn` layer that runs **after** `require_auth`
(which already injected `AuthedUser{username, role, csrf_token}`), and returns
`403 {"error":"forbidden"}` unless `role == "admin"`. Applied only to the
`/admin/*` router. (F's setup makes the first user `admin`, so this is satisfied
in practice; the check is defense-in-depth for future non-admin roles.)

## Emergency mode (the risk relaxation)

Add `is_emergency: bool` (`#[serde(default)]`, default false) to
`risk::request::OrderRequest`. When true, `risk::validate::evaluate` **skips**:
- **marketability** (already skipped for bracket children / stop_limit),
- **freshness** (a stale quote must never trap an exit),
- **size caps** (a close *reduces* exposure; a max-notional cap blocking an exit
  is backwards).

It still runs **shape validation** (`well_formed`, `bracket_legs`) — an
emergency close is a plain `market` `sell`, so this is cheap and catches a
malformed synthesized request. `is_emergency` is set **only** by the flatten
handler when it synthesizes closes; it is never accepted from the public
`POST /orders` body path in a way that lets a normal caller self-exempt (the
flatten handler constructs the request server-side).

> Note: `is_emergency` and `is_bracket_child` are the two internal bypass flags.
> Neither is meaningful on the operator-facing order-ticket path; both are set by
> server-side synthesizers only.

## Flatten mechanism

1. Enumerate every instrument with a non-zero **net** position from `oms_orders`
   (a new `db::net_positions()` → `Vec<(instrument_id, net_qty)>`, the all-rows
   analogue of D's `db::net_position(id)`).
2. For each, reuse D's close path: resolve the Alpaca position symbol
   (slashless for crypto — the D bug fix), read broker `qty_available`, size
   `close::closeable_qty(net, avail)` (fee-shave aware), pick TIF (crypto→GTC,
   else DAY), build a `market` `sell` `OrderRequest` with `is_emergency = true`,
   and route it through D's existing `submit_order` (write-ahead → risk → paced
   Alpaca). Collect the per-instrument result into the summary.

## Cancel-all mechanism

`TradingClient::cancel_all_orders()` → broker `DELETE /v2/orders` (Alpaca cancels
all open orders and returns a per-order status array). Parse into the `canceled`
summary. Cancellation is not a new order and carries no risk exposure, so it goes
direct to the broker (consistent with "cancels are safe"); this is not a
principle-#2 exception because no order is *created*.

## Audit

New migration `0004_admin.sql` → table `admin_actions`:

| column | type | notes |
|---|---|---|
| id | bigserial PK | |
| action | text | `cancel_all` \| `flatten_all` \| `panic` |
| username | text | from `AuthedUser` |
| result | jsonb | the summary object above |
| ts_ns | bigint | `common::time::now_unix_ns()` |
| created_at | timestamptz default now() | |

One row per admin call (written after the sweep, best-effort — an audit-write
failure is logged, never fails the response, mirroring D's rejection-audit
handling).

## Wiring

The `/admin` router is mounted (behind `require_auth` + `require_admin`) whenever
the submit path is live (DB pool + `Arc<TradingClient>` present) — it shares the
same `Arc<TradingClient>` (global RateGate) as D and E. When submit is disabled
or the DB is down, `/admin/*` is absent (same degradation as the order routes).
Not independently env-gated — it is a safety control, available whenever trading
is.

## Module layout

```
services/core-api/src/admin/
  mod.rs        pub use; router()
  guard.rs      require_admin middleware
  cancel.rs     cancel-all handler + summary types
  flatten.rs    flatten-all handler (enumerate net positions → emergency close)
  http.rs       AdminState, router(), panic handler, audit write
  db.rs         net_positions(), record_admin_action()
migrations/0004_admin.sql
```
(`risk::request::OrderRequest` gains `is_emergency`; `risk::validate` honors it.
`submit::db` gains `net_positions`. `TradingClient` gains `cancel_all_orders`.)

## Testing

- **Unit:** `require_admin` (403 non-admin, pass admin); emergency `evaluate`
  bypasses marketability+freshness+size but still rejects a malformed request and
  passes a well-formed market sell; `flatten` builds one emergency close per
  non-zero net position with correct sizing/TIF/symbol; summary assembly folds
  successes + errors; cancel-all response parsing.
- **DB integration** (gated, real postgres:16): `net_positions()` returns only
  non-zero nets across instruments; `record_admin_action` round-trips the jsonb
  summary.
- **Live paper smoke:** open 1–2 positions + a resting limit order →
  `POST /admin/panic` → summary shows the cancel + closes, book goes flat, an
  `admin_actions` row is written; a second `/admin/panic` is a clean no-op;
  non-admin (if a non-admin user exists) → 403; unauth → 401; no-CSRF → 403.

## Out of scope (YAGNI)

Per-instrument emergency close (the existing `/positions/{id}/close` covers it);
scheduled/auto kill-switch; a UI panic button (a follow-up H addition once this
lands); non-admin role taxonomy beyond the single admin.
