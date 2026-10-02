# Fixture provenance

Raw vendor response bodies, saved byte-for-byte as returned (`curl -o`), for
PLAN B3's adapters (issue #180 T2). Captured just after the regular session of
**Thursday 2026-10-01** (capture times are UTC on 2026-10-02, i.e. the evening
of 10-01 in New York). Never edit these files: a new capture is a new file
(CLAUDE.md: golden fixtures are captured real wire frames, never hand-written).

No key, token or auth header appears in any file or below. Keys were sent as
headers wherever the vendor allows it; FRED v1 takes `api_key` as a query
parameter, shown here as `<redacted>`.

## Alpaca

Auth: `APCA-API-KEY-ID` / `APCA-API-SECRET-KEY` headers. Data host
`https://data.alpaca.markets` with `feed=sip`; trading host is the **paper**
host. Paths found from `alpaca-rs-client` 0.4.2.

| File | Captured (UTC) | Endpoint | HTTP | Bytes | Found via |
|---|---|---|---|---|---|
| `alpaca/movers.json` | 2026-10-02T02:34:32Z | `GET /v1beta1/screener/stocks/movers?top=20` | 200 | 2972 | `data::screener` `movers` |
| `alpaca/snapshots.json` | 2026-10-02T02:34:32Z | `GET /v2/stocks/snapshots?symbols=NVDA,SOXL&feed=sip` | 200 | 1269 | `StockHistoricalDataClient::snapshots` |
| `alpaca/bars_1d_nvda.json` | 2026-10-02T02:34:32Z | `GET /v2/stocks/NVDA/bars?timeframe=1Day&start=2026-05-25&limit=80&adjustment=raw&feed=sip&sort=desc` | 200 | 9240 | `StockHistoricalDataClient::bars_for_symbol` |
| `alpaca/news_nvda.json` | 2026-10-02T02:34:33Z | `GET /v1beta1/news?symbols=NVDA&start=2026-09-25T00:00:00Z&limit=8&sort=desc` | 200 | 7979 | `data::news` (`NewsRequest`) |
| `alpaca/asset_nvda.json` | 2026-10-02T02:34:33Z | `GET https://paper-api.alpaca.markets/v2/assets/NVDA` | 200 | 459 | `trading` assets |
| `alpaca/asset_soxl.json` | 2026-10-02T02:34:33Z | `GET https://paper-api.alpaca.markets/v2/assets/SOXL` | 200 | 487 | `trading` assets |

Observations worth knowing:
- The bars response for 80 bars carries a non-null `next_page_token` (the
  start date reaches back further than 80 sessions); one page is the 80 asked for.
- Movers include warrants and sub-dollar names (`VEEAW` at $0.034, +155%):
  the screener is a funnel, and B4's price/spread/volume filters do the work.
- **`asset_soxl.json` says `"shortable": true`.** CLAUDE.md (Testing) records
  SOXL as `shortable: false` as of 2026-08-02. Shortability is per asset and
  changes; this capture is the newer evidence.

## Massive

Pending: no Massive key in the operator's `.env` at capture time.

## Finnhub

Pending: no Finnhub key in the operator's `.env` at capture time.

## FRED

Pending: no FRED key in the operator's `.env` at capture time.

## Plan-tier refusals

None so far: every Alpaca endpoint above answered 200 on the operator's plan
(SIP feed included).
