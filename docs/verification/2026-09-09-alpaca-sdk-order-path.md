# The order path on `alpaca-rs-client`, verified live (paper)

**Date:** 2026-09-09 · **Account:** `PA34F0YHZ7B7` (Alpaca **paper**) · **Cluster:** k3d, armed

The submit path was migrated from hand-rolled HTTP onto `alpaca-rs-client`
0.2.0. A green `cargo test`, clean clippy and a passing wire-shape assertion are
NOT evidence for this platform — all three have passed while every authed route
crashed. So the migrated binary was deployed and made to place a real order.

## What was run

Deployed the migrated `core-api` to k3d (`SUBMIT_ENABLED=true`,
`ALPACA_CRYPTO_ENABLED=true`, `RECONCILE_ENABLED=true`), then drove
`POST /orders` and `POST /positions/{id}/close` as a service principal.

Crypto deliberately: it fills in-session, so a round trip is observable now
rather than at the next open.

## The buy, at the broker

`POST /orders` → **HTTP 202**, broker id `f1c229be-406b-474a-ac71-4fe4141865c4`.

| Field | Value | What it proves |
|---|---|---|
| `status` | `filled` | the path works end to end through the SDK |
| `time_in_force` | **`gtc`** | crypto still FORCED to GTC — the request asked for `day`, and Alpaca rejects DAY for crypto |
| `notional` / `qty` | `12` / `null` | the notional path survived; it was not coerced into `qty` |
| `client_order_id` | `capy-0f716f48-…` | our minted idempotency key carried through the typed field |
| `symbol` | `BTC/USD` | slashed venue symbol from the registry |
| `extended_hours` | `false` | crypto never carries the flag — there is no session to extend |
| fill | `0.000150538 @ 78165.232` | |

Those are exactly the asset-class rules the hand-rolled body builder existed to
enforce. They are now enforced by typed construction, and the wire says they
survived.

## The close

`POST /positions/BTC-USD.X/close` → **HTTP 202**, broker id
`37b608e0-4e80-4e12-8e5f-7416988e5bb5`, `filled`, `gtc`.

Sold `0.000150161` against a bought `0.000150538`. The difference is the
**fee-shave**: a notional crypto buy is charged in kind, so a close must sell
`min(ledger_qty, broker qty_available)` or be rejected for insufficient balance.
That rule survived the migration too.

## Reconcile

Both orders landed in `oms_orders` with fills matching the broker to the cent:

```
INSTRUMENT  SIDE  STATUS  FILLED       AVG_PX     ORIGIN
BTC-USD.X   2     4       0.000150161  78067.2    1
BTC-USD.X   1     4       0.000150538  78165.232  1
```

## Account left as found

- **0 BTC positions** — the test position was opened and closed.
- **1 SOXL long (qty 9)** with a resting protective `sell stop`, `accepted`.
  NOT a test artifact: the `soxl-long-only` bot opened it during the session,
  and it is guarded, which is principle 6 doing its job. Left alone
  deliberately — flattening another actor's protected position would be the
  more dangerous act.

## Not covered by this run

- The **equity** submit path (market closed; crypto was used precisely because
  it fills now). The asset-class branch is exercised by unit tests, not by this
  order.
- The **bracket** path — no bracket was placed here.
- The **short** path.
- WebSocket ingest (`broker_stream`, market data) is still hand-rolled; it was
  not part of this slice.
