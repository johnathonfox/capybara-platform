# T1 (#180): reduce-only closes skip the entry gates — live paper

Verifies PR #174 (merged without this check). Run 2026-10-02 02:44–02:46 UTC
(2026-10-01 evening Pacific) against the **live Alpaca PAPER account**
(account number prefix `PA`; `GET /capabilities` → `"mode":"paper"`). Code at
`main` @ `5d918c2`. No credential was printed, echoed or logged.

**Result: PASS.** The entry was refused 422 `exceeds_notional` under
`SUBMIT_MAX_NOTIONAL=50`. The close of a ~$98 position went through under the
same cap and filled. **The account ended flat: 0 positions, 0 open orders**,
checked directly at `https://paper-api.alpaca.markets` (`GET /v2/positions` →
`[]`, `GET /v2/orders?status=open` → `[]`).

## Environment

Plain processes and throwaway containers in a cloud session (no k3d, Tilt or
Compose): `postgres:16` on 55432, `redis:7` on 56379, Redpanda v24.2.7 on 9092,
with topics `broker.order_updates.v1`, `oms.order_events.v1` and the four `md.*`
topics created fresh. core-api only, on `127.0.0.1:8088`, with
`AUTH_ENABLED=false`, `SUBMIT_ENABLED=true`, `RECONCILE_ENABLED=true`,
`RECONCILE_INTERVAL_SECS=5`, `RECONCILE_LOOKBACK_SECS=3600`, a throwaway
`BOT_SERVICE_TOKEN`, and `ALPACA_TRADING_REST_URL=https://paper-api.alpaca.markets`.
No marketdata database existed, so the overnight gap check logged
"degrade to Unknown" (expected; it does not affect this test).

## Steps

| # | Action | Expected | Observed |
|---|---|---|---|
| 1 | Flat check: broker positions + open orders, core-api `/positions` | empty | `[]`, `[]`, `[]` — **PASS** |
| 2 | `SUBMIT_MAX_NOTIONAL=200`; `POST /orders` buy $100 notional `BTC-USD.X`, market, gtc | 202, fill, ledger shows it | 202; filled 0.001153877 @ 84954.585; ledger `net_qty 0.001153877`, broker `qty 0.001150989` (fee-shaved) — **PASS** |
| 3 | Restart core-api with `SUBMIT_MAX_NOTIONAL=50` | ready | `/readyz` 200 |
| 4 | `POST /orders` buy $100 notional `BTC-USD.X` | 422 `exceeds_notional`, nothing placed | **422**, `exceeds_notional: estimated notional 100 exceeds max 50`; no broker order — **PASS** |
| 5 | `POST /positions/BTC-USD.X/close` | 2xx and a fill | **202**; sold 0.001150989 @ 84945.772 (`min(ledger, broker qty_available)`) — **PASS** |
| 6 | Flat check | empty | broker positions `[]`, open orders `[]` — **PASS** |

## Orders placed (exactly two, both filled)

| side | client_order_id | broker order id | qty | filled_at (UTC) |
|---|---|---|---|---|
| buy | `capy-47137644-3869-401b-8477-81a614b5b947` | `1326d2d6-bd14-47a3-b4fe-2e0c73ddafd5` | 0.001153877 | 02:44:59.83 |
| sell (close) | `capy-62d62442-8d1b-46f6-99d2-cb54094285f1` | `d42b7613-728c-41f6-aebf-b8b0232b29bc` | 0.001150989 | 02:45:25.50 |

The step-4 rejection minted `capy-f3752c85-092e-49d7-8f55-ed13bf5d27a1` and
placed nothing at the broker.

## Note: ledger dust

After the close, the core-api ledger shows `BTC-USD.X net_qty 0.000002888`
while the broker holds nothing. That is exactly the buy's fee shave
(0.001153877 − 0.001150989). It is the known crypto fee-shave residue
(see `2026-07-31-sp3-b5-live-paper.md` and BACKLOG's fee-dust entry). It was
not introduced by #174, and the account is flat at the broker.
