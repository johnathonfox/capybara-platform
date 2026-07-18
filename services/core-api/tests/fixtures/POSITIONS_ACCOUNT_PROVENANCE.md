# Positions/account golden fixtures — provenance

`alpaca_positions.json` — a REAL `GET /v2/positions` response captured live from
the Alpaca **paper** account (creds from `.env`, never committed), during
bot-runtime slice L (Task 2) implementation. Captured after placing one small
paper order ($15 notional `BTC/USD` market buy, GTC) so the array is non-empty.
Note the vendor returns the crypto symbol in slashless form (`BTCUSD`) on
`/v2/positions` — a real quirk (see `docs/legacy/LESSONS.md`), preserved here
verbatim rather than normalized.

`alpaca_account.json` — a REAL `GET /v2/account` response captured from the same
paper account, same session. Contains `equity`/`last_equity` (the intraday
kill-switch baseline inputs). No API credentials appear in the body — auth is
carried in request headers, not the response.

Never hand-edit either file. Regenerate by re-running the `curl` capture in
`docs/superpowers/plans/2026-07-17-bot-runtime.md` Task 2 Step 3 if the decoder's
expected shape ever changes.
