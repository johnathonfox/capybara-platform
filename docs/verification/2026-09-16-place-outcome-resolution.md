# A place_order error is resolved against the broker (#77, #78, #82)

**PASS, live paper, 2026-09-16, regular session.** Alpaca **paper** account
`PA34F0YHZ7B7`. Credentials from `.env`, never printed.

## #77 — SDK calls bounded (11:20–11:25 ET)

k3d core-api `capybara_core-api:sdk-timeout-1789571956@sha256:cef22a4b…`
(Running pod's `imageID` checked). Re-ran the protection-sweep script
(`2026-09-16-protection-sweep-truth.md`) against it as a broker-integration
smoke: bracket entry `202` → legs cancelled at the broker → `prot-0` re-armed →
recorded stop cancelled → `prot-1` re-armed → Close `202` → flat, **0 AAPL
orders**. `timed out` appears 0 times in core-api's log. The bound itself is
proven by `sdk_calls_are_bounded_by_the_configured_timeout` (a broker that never
answers; fails in 10s without the fix) — a hung Alpaca cannot be staged live.

## #78/#82 — fault proxy between core-api and Alpaca (11:29 ET)

A local core-api (`SUBMIT_ENABLED=true`, `AUTH_ENABLED=false`, reconcile and
broker stream OFF, so it cannot collide with the armed k3d stack) with
`ALPACA_TRADING_REST_URL` pointed at a proxy in front of `paper-api`. The proxy
passes everything through except as scripted below. Orders: `AAPL.US` buy 1
limit at 50% of last, `day` — cannot fill.

| Case | Proxy | core-api | Row | Broker |
|---|---|---|---|---|
| **A** order lands, response lost | forward `POST /v2/orders` (Alpaca `200`), answer `500`; the SDK's two retries are forwarded too and **Alpaca refuses them `422`** (duplicate `client_order_id`) | **`202 submitted`**, broker id `4fc0be24…` | `submitted` + broker id | `new` |
| **B1** order never reaches Alpaca | drop `POST`, answer `500` ×3; lookup passes → `404` | `502` "the broker holds no order under this client_order_id, so nothing was placed" | `failed` | `404` |
| **B2** same key retried, broker healthy | pass | **`202 submitted`** — re-sent, not echoed | `submitted` + broker id | `new` |
| **C** place AND lookup fail | drop `POST` ×3, lookup `500` ×3 | `502` `outcome: unknown`, `status: pending` | **`pending`** (reconcile resolves) | `404` |
| **D** failed row retried with a different limit price | pass | **`409`** "already used for a different order" | `failed` | `404`, **0 requests reached the proxy** |

Case A is #78 exactly as filed: Alpaca accepted the order, the SDK's same-key
retries were refused as duplicates, and the old handler recorded the live order
`failed` with a null broker id.

## Account

Both orders that reached Alpaca (A, B2) were cancelled at the end (`204`,
final status `canceled`). No position or resting order was left by this run.
The account's only holdings remain the k3d SOXS bot's `SOXS 35` and its bracket.

## Protective equity stops declare `*_to_close` (11:26 and 11:33 ET)

**Measured first, with AAPL flat:** `sell stop 1 @150 day` WITH
`position_intent: sell_to_close` → **`422 42210000` "position intent mismatch,
inferred: sell_to_open, specified: sell_to_close"**; the same order WITHOUT an
intent → **accepted, `position_intent: sell_to_open`** (cancelled at once,
`204`; 0 AAPL orders after). An intent-less stop on a flat, shortable equity is
exactly #79's stray short-opening order, and Alpaca will refuse it if told the
order closes.

**Then on k3d** (`close-intent-1789572709@sha256:3a8f1d34…`, the whole stack):
the protection-sweep script again — bracket → legs cancelled → `prot-0` →
recorded stop cancelled → `prot-1` → Close → flat, 0 AAPL orders. Both
re-armed stops were ACCEPTED on a real long position and the broker records
them as `position_intent: sell_to_close`.

## Re-verified after moving the #77 fix into the SDK (12:19–12:25 ET)

The per-call wrapper was replaced by `alpaca-rs-client` **0.4.1**
(`HttpOptions`, published from johnathonfox/alpaca-rs-client#7), configured with
`ALPACA_HTTP_TIMEOUT_SECS` / `ALPACA_CONNECT_TIMEOUT_SECS`; the stack was
rebased onto it. Both live runs were repeated on the rebased stack:

- **Fault proxy (local core-api):** identical outcomes — A `202 submitted`
  (broker `new`), B1 `502 failed` / broker `404`, B2 `202 submitted`, C `502
  pending` / `outcome: unknown`, D `409`. Both real orders cancelled (`204`).
- **k3d** `capybara_core-api:sdk041-1789575574@sha256:f1e2d756…`: bracket →
  `prot-0` → `prot-1` → Close → AAPL flat, 0 AAPL orders; no WARN, no timeouts.
