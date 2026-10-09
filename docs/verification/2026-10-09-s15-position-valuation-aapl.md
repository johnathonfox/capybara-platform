# S15: position valuation on the paper host, an AAPL long and short

**Date:** 2026-10-09, 12:11–13:52 ET, regular session
**Host:** `capybara-paper` (devbox overlay), Alpaca **paper** account
**Driver:** the operator, through the paper host's web UI. This session has
no Alpaca keys. Broker frames were captured on the host with a one-off
`curlimages/curl:8.10.1` pod that read the keys from `trading-secrets`
through `envFrom` and never printed them.
**Builds:**
- `8148d29` at the start.
- `669d7f9` from 12:31:28 ET. That push redeployed core-api during the run.
  The long's closing sell had filled at 12:30:31 ET, so no order was in
  flight. No pushes were made to the paper host for the rest of the run.

## What was done and what it showed

| ET | Action / capture | Evidence |
|---|---|---|
| 12:11:46 | Buy 1 AAPL.US, market, Manual | Blotter: FILLED 1 @ 334.08 |
| ~12:15 | `GET /v2/positions` captured | One row: `qty "1"`, `avg_entry_price "334.08"`, `side "long"`, `market_value "334.335"`, `cost_basis "334.08"`, `unrealized_pl "0.255"`, `unrealized_plpc "0.00076"`, `current_price "334.335"`. Committed byte for byte as `services/core-api/tests/fixtures/alpaca_positions_aapl_long.json` (`669d7f9`), with a golden test |
| 12:30:31 | Sell 1 AAPL.US | Blotter: FILLED 1 @ 334.62. This closed the long, realized +$0.54 |
| after | `GET /v2/positions` | `[]`: flat |
| ~12:40 | Sell 1 AAPL.US while flat, which opens a short | Positions panel "as of 12:40:05 ET": Ledger −1, Broker −1, Live −1, Avg price 334.62, **Mkt value −$334.64**, **Unrealized −$0.02 (−0.01%)** in red, Stop NO STOP |
| ~12:40 | Totals line under the table | "Broker-reported, account-wide, over the 1 position listed …: long $0.00 · short −$334.64 · net −$334.64 · unrealized −$0.02" |
| 13:52:17 | Buy 1 AAPL.US, which covers the short | Blotter: FILLED 1 @ 334.9. The short leg lost about $0.28 |
| after | `GET /v2/positions` | `[]`: the account is flat, as found |

## What this shows

- **A long's valuation is the broker's arithmetic, passed through
  unchanged.** market value = 1 × 334.335, and unrealized = 334.335 − 334.08
  = 0.255. The golden test on the captured frame pins it, together with the
  `AAPL` → `AAPL.US` mapping.
- **A short's market value is negative.** With qty −1, the panel showed
  −$334.64. `exposure_totals`' sign guard expects exactly that: the short
  summed into `short`, and the totals line was shown, not withheld. The
  operator's screenshot is the evidence for this. No `/v2/positions` frame was
  captured while the short was open (see below).
- **The Source column reads "Manual"** on manual orders. This is one of the
  PR's blotter checks.
- **A full-width row spans the 10-column table.** The settled "Done" outcome
  row did so in the short's screenshot. Every full-width row shares one
  `COLS` constant, including the Close confirm row.
- **The account was left as found.** The first capture held only the AAPL
  long, and both captures after closing returned `[]`.

## Not shown, still open

- **The short's broker frame.** It was not captured, so the short's
  signs (`qty`, `market_value`, `cost_basis`, `side: "short"`) are not
  pinned by a golden fixture. A future 1-share AAPL short with a capture
  closes that.
- **A screenshot of the Close confirm row** on the paper host. The local
  browser check showed it spanning the table (S15 commit), and on the host
  only the outcome row was seen.
- **bot-runtime and idea-scout reading the new `/positions` shape live.**
  Neither read it during the run: no strategy runner exists on the host, and
  idea-scout reads positions only in its 08:30 ET scan. Compatibility is
  pinned by decode tests in both crates (`8148d29`).

## Found during the run, and fixed

- The overnight-gap chip printed its tail percentage at full precision,
  "2.7259210308937716834627457500%". The table grew wide enough to push
  Close off screen (`d57d55f`). The short tail also showed signed under a
  "|p1|" label (`1fe25fa`).
- An idea's "Sources" chips showed raw JSON, for example
  `{"kind":"not_found",…}` for SOXS, an ETF with no Finnhub company profile
  (`d57d55f`).
- The operator asked for bid, ask, spread and a current price on the ticket.
  This became the ticket quote strip, S18 (`26e55d8`, `1fe25fa`).

## S16, the session chip

The operator reported that the top-bar chip "shows market open properly"
during the session. That is the broker's phase, without "(SCHEDULE)". This
is the operator's observation; no screenshot was taken.
