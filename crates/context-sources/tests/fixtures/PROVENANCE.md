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

Auth: `Authorization: Bearer` header, host `https://api.massive.com`. Paths
found from `massive-rs` 0.2.

| File | Captured (UTC) | Endpoint | HTTP | Bytes | Found via |
|---|---|---|---|---|---|
| `massive/grouped_daily.json` | 2026-10-02T03:07:35Z | `GET /v2/aggs/grouped/locale/us/market/stocks/2026-10-01?adjusted=true` | 200 | 1378333 | `AggsApi::get_grouped_daily_aggs` |
| `massive/aggs_1d_nvda.json` | 2026-10-02T03:07:35Z | `GET /v2/aggs/ticker/NVDA/range/1/day/2026-05-25/2026-10-02?adjusted=true&sort=desc&limit=80` | 200 | 9656 | `AggsApi::get_aggs` |
| `massive/news_nvda.json` | 2026-10-02T03:07:35Z | `GET /v2/reference/news?ticker=NVDA&limit=8&order=desc&sort=published_utc` | 200 | 22888 | `ReferenceApi::list_ticker_news` |

- `grouped_daily.json` and `aggs_1d_nvda.json` carry `"status": "DELAYED"`:
  the plan serves delayed data. Fine for the post-close scan; not a live quote.
- Volumes can be fractional (`"v": 98591999.144842`), so they need `Decimal`, not an integer type.
- `next_url` values carry an opaque cursor only (no key).

## Finnhub

Auth: `X-Finnhub-Token` header, host `https://finnhub.io/api/v1`. Paths
found from `finnhub-client-rs` 0.1.

| File | Captured (UTC) | Endpoint | HTTP | Bytes | Found via |
|---|---|---|---|---|---|
| `finnhub/earnings_calendar.json` | 2026-10-02T03:07:36Z | `GET /calendar/earnings?from=2026-10-02&to=2026-10-16` | 200 | 34116 | `calendar().earnings` |
| `finnhub/company_news_nvda.json` | 2026-10-02T03:07:36Z | `GET /company-news?symbol=NVDA&from=2026-09-25&to=2026-10-02` | 200 | 131458 | `news().company_news` |
| `finnhub/profile_nvda.json` | 2026-10-02T03:07:36Z | `GET /stock/profile2?symbol=NVDA` | 200 | 431 | `stock().company_profile2` |

- The calendar is whole-market (219 events in 14 days); many rows have `"hour": ""` and null estimates.
- `marketCapitalization` is in millions of USD.

## FRED

Auth: v1 `api_key` query parameter (shown as `<redacted>`), host
`https://api.stlouisfed.org/fred`. Path found from `fred-client-rs` 0.2
(`series/observations`). Each file is the newest 30 observations.

| File | Captured (UTC) | Endpoint | HTTP | Bytes | Found via |
|---|---|---|---|---|---|
| `fred/DFF.json` | 2026-10-02T03:07:36Z | `GET /series/observations?series_id=DFF&file_type=json&sort_order=desc&limit=30&api_key=<redacted>` | 200 | 3125 | `series::observations` |
| `fred/DGS10.json` | 2026-10-02T03:07:37Z | `GET /series/observations?series_id=DGS10&file_type=json&sort_order=desc&limit=30&api_key=<redacted>` | 200 | 3117 | `series::observations` |
| `fred/DGS2.json` | 2026-10-02T03:07:37Z | `GET /series/observations?series_id=DGS2&file_type=json&sort_order=desc&limit=30&api_key=<redacted>` | 200 | 3121 | `series::observations` |
| `fred/VIXCLS.json` | 2026-10-02T03:07:38Z | `GET /series/observations?series_id=VIXCLS&file_type=json&sort_order=desc&limit=30&api_key=<redacted>` | 200 | 3150 | `series::observations` |
| `fred/CPIAUCSL.json` | 2026-10-02T03:07:38Z | `GET /series/observations?series_id=CPIAUCSL&file_type=json&sort_order=desc&limit=30&api_key=<redacted>` | 200 | 3207 | `series::observations` |
| `fred/UNRATE.json` | 2026-10-02T03:07:38Z | `GET /series/observations?series_id=UNRATE&file_type=json&sort_order=desc&limit=30&api_key=<redacted>` | 200 | 3091 | `series::observations` |

- Values are strings (`"3.88"`); FRED uses `"."` for a missing observation.
- Daily series end 2026-09-30, monthly CPI/UNRATE end 2026-08-01: the latest release lags the session.

## Plan-tier refusals

None. Every endpoint above answered 200 on the operator's plans (Alpaca SIP
included). Massive serves DELAYED aggregates on this plan.
