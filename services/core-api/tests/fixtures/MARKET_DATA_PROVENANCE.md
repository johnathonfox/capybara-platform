# Market-data golden fixtures: provenance

Four REAL Alpaca market-data answers for AAPL:

- `alpaca_latest_quote_aapl_default.json`
- `alpaca_latest_quote_aapl_sip.json`
- `alpaca_latest_quote_aapl_iex.json`
- `alpaca_daily_bars_aapl.json`

`deploy/runners/probe-quote-feed.sh` printed them with the paper host's keys on
**2026-10-10 at 21:14:46Z**, a Saturday. The probe ran as a step of the `deploy-devbox` job:

- run 38085576784, attempt 3;
- job 114315058029;
- commit `b17a1312d96021954278298f419c4e0991a6f78c`.

Each file is the body exactly as the probe printed it, with no reformatting and no trailing
newline. Each was copied from that job's log, where every body is the line after
`== <name> HTTP 200`. Two independent re-transcriptions of the log matched these files
byte for byte (`cmp`, sha256), so the copy is exact.

Requests (curl inside a pod on the host; the keys came from the environment, never from
argv):

| File | Request (`https://data.alpaca.markets`) | Status |
|---|---|---|
| `…_default.json` | `GET /v2/stocks/quotes/latest?symbols=AAPL` | 200 |
| `…_sip.json` | the same, plus `&feed=sip` | 200 |
| `…_iex.json` | the same, plus `&feed=iex` | 200 |
| `alpaca_daily_bars_aapl.json` | `GET /v2/stocks/AAPL/bars?timeframe=1Day&adjustment=split&sort=desc&limit=80&start=2026-05-28&feed=sip` | 200 |

The same run's calendar read (`GET /v2/calendar` for 2026-10-10) answered `[]`: no session
that day. It is not kept, because nothing in core-api reads the calendar.

## What the frames pin down

- **Numbers are bare JSON numbers** (`"bp":336.02`, `"o":330`), never strings. The SDK
  reads the literal text through `de::decimal`, so every value lands as an exact
  `Decimal` with the vendor's own scale. The stubs in `market_quote_it` and
  `protect_sweep_it` send quoted strings instead. The SDK accepts both, and only these
  frames show which one the wire really uses.
- **Quote timestamps carry nine fractional digits** (`.905591117Z`), and `Touch.ts_ns`
  keeps all nine.
- **The account's default tape is SIP.** The default and `feed=sip` bodies are
  byte-identical. That is a fact of this capture, not a rule: the probe asked the two a
  moment apart on a Saturday, with nothing quoting, and a capture taken while the book
  moves can differ. The probe prints the default only for comparison; it judges only the
  pinned feed (`sip`).
- **IEX's own book after the close is not a market.**
  - IEX answered with a `0.01` bid and a `335.99` ask, both on IEX (`V`), last updated
    16:36 ET.
  - That quote is two-sided by every check that only asks for a positive bid. Its
    midpoint is 168.00, half the price.
  - The gap gate prices from the higher side, so it is unaffected. The risk engine's
    notional estimate used the mid, so it checked this quote at half the price; since
    BACKLOG `F-30` (2026-10-11) it prices at the higher side too, and
    `market_data_golden` pins that on this frame.
- **Daily bars are stamped at Eastern midnight** (`T04:00:00Z` in daylight time). Holidays
  are absent: 2026-06-19, 2026-07-03 and 2026-09-07.
- **The probe's request is not core-api's.** The probe asks for the newest 80 bars, newest
  first, so this page carries a `next_page_token`. It decodes to
  `AAPL|D|1781582400000000000`, the 2026-06-16 session, which is the bar before this
  page's oldest one.
  - core-api's `TradingClient::daily_bars` asks oldest first and sets no limit of its own.
    The SDK then sends its page size (`limit=10000`), which holds the whole window, so the
    answer is one page with no token.
  - `daily_bars_from` sorts either way.
  - Because of the token, `market_data_golden` decodes this page through
    `SymbolBarsResponse` and does not serve it through the SDK's page-following read.

Tests:

- `tests/market_data_golden.rs` decodes all four frames through the production parsers:
  `TradingClient::latest_quote_detailed`, the SDK's bars type, `daily_bars_from`,
  `completed_bars`, `atr` and `suggest`.
  - The ATR is pinned to 6.7518, a value computed independently from the same JSON.
- `tests/gap_gate_it.rs` serves the SIP frame, re-keyed in symbol, prices and time only.

No credentials appear in any body: auth travels in request headers.

**Never hand-edit these files.** To refresh them, deploy to the paper host and copy each
body from the `deploy-devbox` job's step "Equity feeds are readable with this host's keys"
(`.github/workflows/ci.yml`; in the raw log its group header reads `Run
deploy/runners/probe-quote-feed.sh`).
The quote fields move every session, so a refresh also changes the values the tests pin.
