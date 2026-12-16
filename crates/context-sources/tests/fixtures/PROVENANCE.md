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

### Corporate actions and multi-symbol bars (F-44 D slice 0), captured 2026-10-23

Captured on the paper host for the scout's swing funnel
(`docs/superpowers/specs/2026-10-23-f44d-scout-swing-funnel-design.md`) by
paper-run `ca-types` and `bars-many`
([run 39967002454](https://github.com/johnathonfox/capybara-platform/actions/runs/39967002454))
and `ca-ahead`
([run 39967241145](https://github.com/johnathonfox/capybara-platform/actions/runs/39967241145)).
Each run printed every body gzip+base64 with the sha256 and byte count of the
response bytes. Each file below was decoded from that log and matched both
before it was committed. Data host `https://data.alpaca.markets`, same
headers. Paths from `alpaca-rs-client` 0.4.2 (`CorporateActionsClient`,
`StockHistoricalDataClient`). `TYPES` is the swing funnel's ten:
`reverse_split,forward_split,unit_split,stock_dividend,spin_off,cash_merger,stock_merger,stock_and_cash_merger,redemption,worthless_removal`.

| File | Captured (UTC) | Endpoint | HTTP | Bytes | sha256 |
|---|---|---|---|---|---|
| `alpaca/corporate_actions_named_2026-10-23.json` | 14:07:54Z | `GET /v1/corporate-actions?symbols=CTVA,AMTD,CAPS,FRGT,GP,INNI,OBAI,SLN,PTC,OPCH,PCRX,BMBL&types=TYPES&start=2026-09-01&end=2026-10-23&limit=1000` | 200 | 1850 | `0154f2c6…ae09f08a1` |
| `alpaca/corporate_actions_market_2026-10-23.json` | 14:07:54Z | `GET /v1/corporate-actions?types=TYPES&start=2026-09-15&end=2026-10-23&limit=1000` | 200 | 56006 | `b6859932…3e3c95aa7` |
| `alpaca/corporate_actions_ahead_2026-10-23.json` | 14:09:36Z | `GET /v1/corporate-actions?types=TYPES&start=2026-10-24&end=2026-12-31&limit=1000` | 200 | 7456 | `43d38b40…080d02c42` |
| `alpaca/corporate_actions_redemptions_2026-10-23.json` | 14:09:36Z | `GET /v1/corporate-actions?types=redemption&start=2026-01-01&end=2026-10-23&limit=1000` | 200 | 47 | `fea17f17…b078d3b08` |
| `alpaca/bars_1d_multi_p1_2026-10-23.json` | 14:08:00Z | `GET /v2/stocks/bars?symbols=NVDA,SPY,CTVA&timeframe=1Day&start=2026-06-15T00:00:00Z&end=2026-10-23T03:59:00Z&limit=100&adjustment=split&feed=sip&sort=asc` | 200 | 10778 | `be9e9cd2…ef0cc95c9` |
| `alpaca/bars_1d_multi_p2_2026-10-23.json` | 14:08:00Z | the same, `&page_token=TlZEQXxEfDE3ODI3MDU2MDAwMDAwMDAwMDA=` | 200 | 11492 | `c5211a46…deaaefbfa` |
| `alpaca/bars_1d_multi_p3_2026-10-23.json` | 14:08:00Z | the same, `&page_token=U1BZfER8MTc4MzkxNTIwMDAwMDAwMDAwMA==` | 200 | 8280 | `a6826ac0…de8ac8a3b` |

What they show, for the corporate-actions mapping (slice 1):
- **The endpoint selects by processing date.** Every row's `process_date`
  falls inside the query's `start..end`, while two rows' ex-dates fall before
  it. Processing can lag the action's own date by up to 22 days (the HPTO cash
  merger; a spin-off and a stock dividend by 21) and lead it by one day.
- **Announced actions are listed ahead, except mergers.** Splits, a
  spin-off, stock dividends and worthless removals appear up to two months
  before they are processed. No merger of any kind appears ahead, and the
  five takeover targets in the named query (SLN, PTC, OPCH, PCRX, BMBL) have
  none at all.
- **The named cases are there.** CTVA's spin-off of VYLR has ex-date
  2026-10-01, and AMTD, CAPS, FRGT, GP, INNI and OBAI have reverse splits with
  ex-date 2026-10-19.
- **No redemption was processed in 2026 up to the capture.** A type with no
  rows is left out of `corporate_actions`, so an empty answer is `{}`.
- **Six weeks of the whole market is one page** (249 actions, 56 KB).
- **A reverse split can carry `new_symbol`, which the SDK's model drops.**
  The market page holds 23. Twenty-two are OTC renames to a `D` suffix
  (`ABEPF` to `ABEPD`). One is a listed rename, VTAK to VJET (ex 2026-10-05).
  An earlier version of this note said all 23 were OTC; slice 1's review
  found VTAK. Alpaca lists no name change for VTAK or VJET either: paper-run
  `ca-renames`
  ([run 40005513401](https://github.com/johnathonfox/capybara-platform/actions/runs/40005513401)),
  asking for both tickers across the ten types plus `name_change`, got the
  reverse split alone (328 bytes, sha256 `17df7eee…c14f5f98`).
- **A unit split names three symbols** (`VACI.U` into `VACI` and `VACI.WS`),
  and a cash merger can come without an acquirer.

And for the multi-symbol bars (stage 2):
- **A page holds `limit` bars across symbols, in symbol order.** NVDA's 91
  sessions span pages 1 and 2, so the client joins pages by symbol.
- **`adjustment=split` does not adjust a spin-off.** CTVA closes at 77.65 on
  09-30 and 12.57 on 10-01.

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

### Reference data (issue #226), captured 2026-10-17

Captured on the paper host by paper-run `massive-reference`
([run 38999203082](https://github.com/johnathonfox/capybara-platform/actions/runs/38999203082),
2026-10-17T03:33Z), which printed each body with the sha256 of its own bytes.
Each file below was saved from that log and matches its printed sha256. Same
auth (`Authorization: Bearer`), same host. Paths from `massive-rs` 0.3.

| File | Endpoint | HTTP | Bytes | sha256 |
|---|---|---|---|---|
| `massive/tickers_page_zkpu.json` | `GET /v3/reference/tickers?market=stocks&active=true&limit=6&ticker.gte=ZKPU` | 200 | 2105 | `38e6203c…` |
| `massive/ticker_details_aapl.json` | `GET /v3/reference/tickers/AAPL` | 200 | 1756 | `9b392f91…` |
| `massive/ticker_details_soxl.json` | `GET /v3/reference/tickers/SOXL` | 200 | 438 | `c41c0229…` |
| `massive/ticker_details_zkpu.json` | `GET /v3/reference/tickers/ZKPU` | 200 | 608 | `30e58dc9…` |
| `massive/ticker_details_mnr.json` | `GET /v3/reference/tickers/MNR` | 200 | 1620 | `2b8feb67…` |
| `massive/ticker_details_et.json` | `GET /v3/reference/tickers/ET` | 200 | 295 | `2389fd12…` |

What the run found, for whoever reads these next:
- **The plan serves the reference endpoints.**
  - The full active stock list took 14 pages of 1,000 (13,255 tickers) in 13 s.
  - Ticker details took about 0.19 s per call.
  - No rate-limit headers came back.
- **`market_cap` is a JSON number in exponent form** (`4.99120956e+12`), so it
  is decoded from the token text.
- **An ETF, a warrant, a unit and a right carry no `market_cap`.** CDIOW (a
  warrant) still carries a share count.
- **`type: UNIT` is not only SPAC units.**
  - Partnership and trust units are typed `UNIT` too (MNR, TXO, GHI, PRT,
    ...), and MNR has a $1.8B market cap.
  - ZKPU, a SPAC unit, carries `sic_code` 6770 (blank checks); MNR carries
    1311.
- **`ET`'s details are an OTC record.** It has `market: otc`, no
  `primary_exchange` and no size facts, although `ET` lists on NYSE.
- **Joined to Alpaca's 13,209 scannable assets by exact symbol, 12,813
  match.**
  - The 396 that do not are almost all NYSE preferreds (`BAC.PRL`) and
    rights (`XFLH.RT`), which the two vendors spell differently.
  - `NE.WSA` is among them.

### The whole-market snapshot (#228)

Captured on the paper host on 2026-10-19 by paper-run `massive-snapshot`
([run 39259289846](https://github.com/johnathonfox/capybara-platform/actions/runs/39259289846)),
`massive-close`
([run 39336979388](https://github.com/johnathonfox/capybara-platform/actions/runs/39336979388))
and `massive-split`
([run 39337306717](https://github.com/johnathonfox/capybara-platform/actions/runs/39337306717)).
Each run printed the body on one line with the sha256 of the response bytes,
and each file below matched it before it was committed. Same auth, same host.
`SnapshotApi::get_snapshot_all` in `massive-rs` 0.3 calls this path with
`market_type=stocks`; the `tickers` parameter only narrows it to five names.

| File | Captured (UTC) | Endpoint | HTTP | Bytes | sha256 |
|---|---|---|---|---|---|
| `massive/snapshot_premarket_2026-10-19.json` | 13:21:16Z | `GET /v2/snapshot/locale/us/markets/stocks/tickers?tickers=AAPL,SOXL,SPY,NVDA,TSLA` | 200 | 2166 | `c55f587f…2bbc40` |
| `massive/snapshot_after_close_2026-10-19.json` | 22:44:01Z | the same, `tickers=AAPL,TSLA,SOXL,NVDA,SPY` | 200 | 2462 | `0764af86…23eddf9` |
| `massive/snapshot_split_exdate_2026-10-19.json` | 22:46:54Z | the same, `tickers=AMTD,CAPS,OBAI,FRGT,GP` | 200 | 2216 | `2d77ba2a…ef8a7e76` |

What they show (`docs/verification/2026-10-19-massive-snapshot.md`):
- **The plan is Starter.** It is 15 minutes delayed, and no body holds
  `lastTrade` or `lastQuote`.
- **Before the open (09:21 ET),** `day` is all zeros and `prevDay` is
  Friday's session.
- **After the close,** `day.c` is the close Alpaca's `dailyBar.c` carried in
  the same probe (AAPL 342.94, TSLA 368.06, SOXL 98.65, NVDA 217.09, SPY
  766.48), and `prevDay.c` its `prevDailyBar.c`.
- **On a split's ex-date,** `prevDay` is already on today's share basis:
  AMTD 29.874, where Alpaca's unadjusted close was 0.4979 (1:60).
- **Volumes arrive as exponent-form fractions** (`5.9946368513045e+07`).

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

### Per-stock earnings, captured 2026-12-16 (operator: per-stock earnings history)

Paper-run `finnhub-earnings-probe`
([run 49900065065](https://github.com/johnathonfox/capybara-platform/actions/runs/49900065065)),
the key passed to curl as a header through `--variable`. Each body was
printed whole (single-line JSON) beside curl's byte count; each file below
matched it.

| File | Endpoint | HTTP | Bytes | sha256 |
|---|---|---|---|---|
| `finnhub/calendar_symbol_NVDA_2026-12-16.json` | `GET /calendar/earnings?symbol=NVDA&from=2025-09-01&to=2027-04-30` | 200 | 360 | `21f19ad29e836d99c9150acae63523cfcadf36b77c4cef08fd581e4ac514fd83` |
| `finnhub/calendar_symbol_MU_2026-12-16.json` | `GET /calendar/earnings?symbol=MU&from=2025-09-01&to=2027-04-30` | 200 | 345 | `696bec5c11a141f336d3f332998379ba05ba9b8eab8115a1383033b04402a254` |
| `finnhub/stock_earnings_NVDA_2026-12-16.json` | `GET /stock/earnings?symbol=NVDA` | 200 | 556 | `e4dfa9a52688e5548010d89df2309c8fc388291a42ee4ea25937dee54b9f47f2` |
| `finnhub/stock_earnings_MU_2026-12-16.json` | `GET /stock/earnings?symbol=MU&limit=8` | 200 | 552 | `dbee173801c2878c4ea94e227aa2fceeee44bac0d3128699b9c76b76bf8ce31c` |

- The symbol calendar reaches about a month back (NVDA's 2026-11-17 report,
  with actuals) and every scheduled report ahead (NVDA 2027-02-23, MU
  2027-03-16), well past the market-wide read's 21 days.
- `/stock/earnings` gives the last four fiscal quarters' EPS only, with no
  report date and no revenue; `period` is a calendar quarter label (NVDA's
  fiscal Q3 2027 is filed under 2026-12-31). `limit=8` still answered four.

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

## ETF holdings sources (ETF look-through S0), captured 2026-10-24

Captured on the paper host for the ETF look-through
(`docs/superpowers/specs/2026-10-24-etf-lookthrough-design.md`) by paper-run
`etf-holdings-probe`
([run 40140074720](https://github.com/johnathonfox/capybara-platform/actions/runs/40140074720),
job 121009773112). The run printed every kept body base64 with the sha256 and
byte count of the response bytes. Each file below was decoded from that log
and matched both before it was committed. The Massive and Alpaca auth is as
above. The iShares file needs no auth. Every Massive and iShares request sent
the User-Agent `capybara-paper-probe/1`; the three Alpaca asset GETs sent
curl's default. Record: `docs/verification/2026-10-24-etf-holdings-probe.md`.

**Capture times.** The pod ran from 22:47:57Z to 22:48:09Z. The times below are
when the harness printed each line of the pod's log, after the pod ended. They
are not per-request capture times, which were not logged.

| File | Logged (UTC) | Endpoint | HTTP | Bytes | sha256 |
|---|---|---|---|---|---|
| `massive/etf_global_constituents_refused_2026-10-24.json` | 22:48:08Z | `GET https://api.massive.com/etf-global/v1/constituents?composite_ticker=SOXX&limit=100` | 403 | 167 | `d4929761…5883802d4` |
| `massive/news_intc_2026-10-24.json` | 22:48:08Z | `GET https://api.massive.com/v2/reference/news?ticker=INTC&limit=10&order=desc&sort=published_utc` | 200 | 25447 | `c436efd1…a29a9383a` |
| `massive/news_amd_2026-10-24.json` | 22:48:08Z | `GET https://api.massive.com/v2/reference/news?ticker=AMD&limit=10&order=desc&sort=published_utc` | 200 | 25014 | `516996bd…2cbbc5988` |
| `ishares/soxx_holdings_2026-10-24.csv` | 22:48:09Z | `GET https://www.ishares.com/us/products/239705/ishares-semiconductor-etf/latest-holdings.csv` | 200 | 6396 | `efc6dd64…c7159059b` |
| `alpaca/asset_soxs.json` | 22:48:09Z | `GET https://paper-api.alpaca.markets/v2/assets/SOXS` | 200 | 469 | `b22771da…bf60dd01b` |
| `alpaca/asset_soxx.json` | 22:48:09Z | `GET https://paper-api.alpaca.markets/v2/assets/SOXX` | 200 | 474 | `a2c89d00…a57b792d1` |
| `alpaca/asset_tqqq.json` | 22:48:09Z | `GET https://paper-api.alpaca.markets/v2/assets/TQQQ` | 200 | 451 | `05957b95…150c289ca` |

- **ETF Global refused.** Massive refuses the ETF Global constituents on this
  plan: `"You are not entitled to this data. Please upgrade your plan"`. It
  also refused QQQ's constituents and SOXL's profile (`/etf-global/v1/profiles`),
  which were not kept.
- **The iShares file is plain CSV, LF line ends, no BOM.**
  - Eight preamble lines: the fund name, `Fund Holdings as of,"Oct 22, 2026"`,
    the inception date, shares outstanding, and four `-` lines.
  - Then a blank line, the header
    `Ticker,Name,Sector,Asset Class,Market Value,Weight (%),Notional Value,Quantity,Price,Location,Exchange,Currency,FX Rate,Market Currency,Accrual Date`,
    and 34 rows, every field quoted.
  - The rows are 30 `Equity`, one `Money Market`, one `Cash Collateral and
    Margins`, one `Futures` (`IXTZ6`, weight 0.00) and one `Cash` (weight
    -0.02).
  - Weights are percent strings and sum to 100.00. Numbers carry thousands
    separators (`"3,959,277,271.11"`).
  - The foreign holdings appear under their US tickers, with `Location` saying
    where the company is: TSM (Taiwan), SKHY (Korea (South)), ASML
    (Netherlands), TSEM (Israel), ASX and UMC (Taiwan), ARM (United Kingdom),
    STM (France).
- **The other two iShares paths serve a web page, not the file.** The ajax
  paths `…/1467271812596.ajax?fileType=csv&fileName=SOXX_holdings&dataType=fund`,
  under both the `ishares-semiconductor-etf` and the
  `ishares-phlx-semiconductor-etf` slug, return about 1.49 MB of HTML under a
  `text/csv` content type. They were not kept.
- **Fund names do not always show leverage, and margin is no leverage signal.**
  - `TQQQ`'s name is `"ProShares UltraPro QQQ"`, with no `3X`.
  - SOXS (−3x) carries 100/100 margin requirements, SOXL (+3x, `asset_soxl.json`)
    75/90, TQQQ (+3x) 75/100, and SOXX (1x) 30/30.
  - So the leverage factor comes from the fund registry, never from the name
    or the margin.
- **Every news article in both captures carries `insights`.** Each insight is
  `{ticker, sentiment, sentiment_reasoning}` for each ticker it names, and
  `sentiment` is one of `positive`, `neutral` or `negative`.
  `sentiment_reasoning` is vendor model prose.

## Plan-tier refusals

- **Massive ETF Global.** `/etf-global/v1/constituents` and
  `/etf-global/v1/profiles` answer 403 on the operator's Massive plan
  (2026-10-24, above). It is a $99/month add-on per dataset.
- **Everything else answered 200** on the operator's plans, Alpaca SIP included.
  Massive serves DELAYED aggregates on this plan.

## SEC EDGAR and Nasdaq Trader (F-50 option B), captured 2026-12-08

Captured on the paper host for universe-facts' move off Massive (DECISIONS
46) by paper-run `f50b-capture`
([run 48133395117](https://github.com/johnathonfox/capybara-platform/actions/runs/48133395117)),
starting 18:42:28Z. curl ran with `--compressed`, so each body is the decoded
bytes a gzip-aware client hands its parser. Each was printed gzip+base64 with
the sha256 and byte count of those bytes; each file below was decoded from the
log and matched both before it was committed. No key: these sources take
none. data.sec.gov was sent the generic client name `Capybara-platform
research probe`; the job sends the operator's `SEC_USER_AGENT`.

| File | Endpoint | HTTP | Bytes | sha256 |
|---|---|---|---|---|
| `nasdaqtrader/nasdaqlisted_2026-12-08.txt` | `GET https://www.nasdaqtrader.com/dynamic/SymDir/nasdaqlisted.txt` | 200 | 347459 | `39bb0b73…6149c6fd4c` |
| `nasdaqtrader/otherlisted_2026-12-08.txt` | `GET https://www.nasdaqtrader.com/dynamic/SymDir/otherlisted.txt` | 200 | 545166 | `f4697781…4c4880a77b` |
| `sec/frame_dei_shares_CY2026Q3I_2026-12-08.json` | `GET https://data.sec.gov/api/xbrl/frames/dei/EntityCommonStockSharesOutstanding/shares/CY2026Q3I.json` | 200 | 558555 | `dee9e5b5…a88cb185ce` |
| `sec/frame_waso_basic_CY2026Q3_2026-12-08.json` | `GET https://data.sec.gov/api/xbrl/frames/us-gaap/WeightedAverageNumberOfSharesOutstandingBasic/shares/CY2026Q3.json` | 200 | 645124 | `e5ce9855…ed7fa` |
| `sec/submissions_CIK0000320193_2026-12-08.json` | `GET https://data.sec.gov/submissions/CIK0000320193.json` (Apple) | 200 | 163708 | `ca5b426d…bfa780a` |
| `sec/submissions_CIK0001652044_2026-12-08.json` | the same, Alphabet | 200 | 152467 | `a94971a8…ae592414` |
| `sec/submissions_CIK0001067983_2026-12-08.json` | the same, Berkshire Hathaway | 200 | 164079 | `a606a971…e091e` |
| `sec/submissions_CIK0001046179_2026-12-08.json` | the same, TSMC (a 20-F filer) | 200 | 162088 | `b5bf2962…99b54` |

Observations worth knowing:
- The cover-page frame leaves out a company that states its count per share
  class (Alphabet); the weighted basic frame has it (12,256,000,000).
- Some values are not share counts: 19 fractional (`935.51`) in the cover
  frame, and McDonald's `706.6` (millions) in the weighted one.
- `CY2026Q4I` already answered 200 with 441 filers; `us-gaap` `CY2026Q4`
  answered 404. A frame period not yet open is a 404.
- `www.sec.gov/files/company_tickers_exchange.json` answered 403 to the
  generic client name the same day; it is captured separately with the
  operator's contact (below).
- Alpaca's asset list in the same run spells punctuated symbols `ABR.PRD`,
  `BRK.B`, `CLBR.U`, `NE.WS`, `NE.WSA` (500 of 13,202 universe symbols).

### SEC's ticker map, captured 2026-12-08 with the operator's contact

Paper-run `f50b-tickers`
([run 48159586564](https://github.com/johnathonfox/capybara-platform/actions/runs/48159586564)),
20:57:08Z, after the deploy wrote `SEC_USER_AGENT` into trading-secrets. The
User-Agent reached curl through `--variable`/`--expand-user-agent`, never argv
or the log. Same gzip+base64, sha256 and byte-count check as above.

| File | Endpoint | HTTP | Bytes | sha256 |
|---|---|---|---|---|
| `sec/company_tickers_exchange_2026-12-08.json` | `GET https://www.sec.gov/files/company_tickers_exchange.json` | 200 | 518861 | `a64333df…789d9b5a` |

10,341 rows; `data` comes before `fields` in the body; 153 rows have a null
exchange. SEC spells classes and preferreds with a dash (`BRK-B`, `BAC-PL`).
