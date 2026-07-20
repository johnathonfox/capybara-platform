# Reconcile golden fixture — provenance

`alpaca_orders.json` — a REAL `GET /v2/orders?status=all&limit=50&direction=asc`
response captured live from the Alpaca **paper** account on 2026-07-15 via raw
REST (creds from `.env`, never committed). These are genuine order objects left
by slice D's live smoke (crypto market buys, equity limit+cancel, rejections).

`expected_reconcile.json` — the frozen `BrokerOrderUpdate` batch that
`reconcile::convert::rest_order_to_update` produces from the above, generated
with `GOLDEN_RECONCILE=1`. Mutation-tested to fail on decoder drift. Never
hand-edit; regenerate after a legitimate convert change.
