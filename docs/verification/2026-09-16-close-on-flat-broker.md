# Close no longer cancels the symbol's orders when the broker is flat (#91) — verified 2026-09-16

Local core-api (`AUTH_ENABLED=false`, SUBMIT armed, stream/reconcile off) on a
throwaway Postgres, against the live Alpaca paper account. The ledger
(`oms_orders`, the only thing `net_position` reads) got ONE synthetic filled
BTC row in that throwaway database; nothing was written to a shared database.

## Flat broker, non-zero ledger (the #91 state)
Ledger `BTC-USD.X 0.0002`; broker `GET /v2/positions/BTCUSD` → 404. A real
resting `buy limit 0.0004 BTC` at 50% of the bid was placed through the same
core-api (status `new`), then `POST /positions/BTC-USD.X/close`:

| binary | Close | resting limit afterwards |
|---|---|---|
| `main` @ 36eff1e | 409 `nothing closeable` | **`canceled`** |
| this change | 409 `nothing closeable: the broker holds no position (ledger shows one)` | `new` (cancelled by the test's cleanup) |

## Regression: a genuinely reserved balance still closes
This change's binary. Bought $15 BTC at the broker (qty 0.000192869), ledger
row of the same qty, a `sell stop_limit` for the whole qty resting →
`qty_available 0`. Close → 202; the stop went `canceled`, the position 404.

Account after every run: 0 open orders, 0 positions.
