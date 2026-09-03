# Portfolio-history golden fixture — provenance

`alpaca_portfolio_history.json` — a REAL
`GET /v2/account/portfolio/history?period=1A&timeframe=1D` response captured
live from the Alpaca **paper** account (creds from `.env`, never committed) on
2026-09-03, while adding the web-ui account panel.

Captured because the panel derives a money figure from `base_value`, and the
decode is the part that breaks when the vendor shape drifts. Hand-writing it
was not an option: the legacy system's fabricated fixtures stayed green while
real frames failed (`docs/legacy/LESSONS.md`).

What the frame pins down:

- `base_value` arrives as a bare JSON **number** whose token is `30000.000000`
  — six trailing zeros the vendor chose to send. Decoding the body through
  `serde_json::Value` would round that through an f64 (`Value::Number` IS an
  f64) before any consumer could read it as a decimal, which is why
  `TradingClient::get_portfolio_history` returns `RawValue` instead.
- 252 daily `equity` samples for a one-year window, of which **the first 140
  are `0.0` and none are `null`**. The window opens 2025-09-03; the account was
  funded 2026-03-26, so 56% of the series is calendar padding for days the
  account did not exist — and the vendor pads with a zero, not a null. Any
  consumer that filters nulls and believes it has cleaned the series is wrong,
  which is what `account_panel::trim_pre_funding` exists to handle. This was
  found by looking at a live response, not in review.
  The `Option<f64>` in the decoder is still correct — the vendor does send
  `null` for genuine gaps — and is covered by a synthetic case in
  `web-ui/src/api.rs`, not by editing this file.
- Sibling keys the decoder deliberately ignores: `base_value_asof`,
  `profit_loss`, `profit_loss_pct`, `timestamp`, `timeframe`.

No API credentials appear in the body — auth is carried in request headers.

Never hand-edit this file. Regenerate with:

```sh
set -a; . ./.env; set +a
curl -s -H "APCA-API-KEY-ID: $ALPACA_KEY_ID" -H "APCA-API-SECRET-KEY: $ALPACA_SECRET_KEY" \
  "https://paper-api.alpaca.markets/v2/account/portfolio/history?period=1A&timeframe=1D" \
  -o services/core-api/tests/fixtures/alpaca_portfolio_history.json
```
