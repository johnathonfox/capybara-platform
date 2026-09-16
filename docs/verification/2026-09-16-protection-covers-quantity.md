# Protection must cover the position's quantity (#94)

**PASS, live paper, 2026-09-16 11:41–11:44 ET.** Alpaca **paper** account
`PA34F0YHZ7B7`, k3d core-api
`capybara_core-api:qty-cover-1789573182@sha256:e3d3cfee…` (Running pod's
`imageID` checked), driven through the platform as `capyop`; faults injected
directly at the broker.

| Step | Evidence |
|---|---|
| Bracket entry, **2** shares | `AAPL.US` buy 2, SL 316.28 → `202`; legs `limit 2 new` + `stop 2 held`; sweep `broker_holds: 1` |
| Both legs cancelled at the broker | `204`, `204` |
| **Partial protection placed at the broker** | `sell stop 1 @316.28 gtc sell_to_close` → `200`; position `qty 2, qty_available 1` |
| **Sweep arms the uncovered share** | 15:41:56Z `protective stop placed … qty 1` (`…-prot-0`); broker now holds two `stop 1` orders, `qty_available 0` |
| Close through the platform | `202` → flat; next pass `retired … broker holds no position` |
| Two passes later | AAPL position `null`, **0 live AAPL orders** |

Before this change the partial stop was "a live stop-shaped order on the
reducing side", so the sweep reported `BrokerHolds` and the second share stayed
naked with `protective_stops_pending` at 0.

The k3d SOXS bot's real bracket (35 shares, `stop held`) read `broker_holds: 1`
on every pass before, during and after the run — the quantity read from real
bracket-leg wire JSON works. No `POSITION UNPROTECTED` in the window.

## Account

AAPL flat, 0 AAPL orders. Remaining holdings: the k3d SOXS bot's `SOXS 35` and
its bracket, unrelated to this run.
