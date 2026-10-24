# ETF look-through S0 on the paper host, 2026-10-24: where an ETF's holdings can come from

**Question:** before anything of the ETF look-through is built, what does
each source return from this host today?
- The design is `docs/superpowers/specs/2026-10-24-etf-lookthrough-design.md`.
- The operator's requests (2026-10-24): "scan the underlying companies in the
  etf for earnings and sentiment"; "have deterministic code check an etf for
  the underlying stock and pull back the earnings dates via the equities";
  "an admin ui to just set if it should use massive or ishares".

The design's decision rule:
1. Use Massive's ETF Global data if the key is entitled.
2. Otherwise use iShares' free daily file, if this host can fetch and parse it.
3. Otherwise ship fund identity, leverage and decay only.

**Run:** paper-run `etf-holdings-probe`, run 40140074720 (job 121009773112),
22:47:57Z to 22:48:09Z, in the harness's curl mode with `MASSIVE_API_KEY`
only. It was a Saturday; every source still answered.

**Read-only:** only GETs to Massive, iShares and Alpaca's paper trading API.
No order was sent, core-api was not called, and the account was untouched. Keys
reached curl through `--variable`/`--expand-header` only, as in every curl
scenario. The kept bodies are now golden fixtures; their provenance and sha256
are in `crates/context-sources/tests/fixtures/PROVENANCE.md` ("ETF holdings
sources").

## Verdict

**Massive refuses; iShares works.**
- **Default source:** the admin toggle (design §9) starts at `ishares`.
  Picking `massive` shows "refused" until the ETF Global Constituents add-on
  ($99/month) is bought.
- **What `ishares` covers:**
  - From SOXX's file: SOXX, plus SOXL and SOXS, which track the same index.
  - Other iShares funds (IBB, EWY, ITB, IWM) once their files are probed.
  - QQQ, TQQQ, SMH and XLK get the fund's identity, leverage and decay, but
    no holdings.

## What each source returned

| Request | HTTP | What came back |
|---|---|---|
| Massive `GET /etf-global/v1/constituents?composite_ticker=SOXX&limit=100` | 403 | `"You are not entitled to this data. Please upgrade your plan at https://massive.com/pricing"` |
| Massive, the same for QQQ (`limit=1`) | 403 | the same |
| Massive `GET /etf-global/v1/profiles?composite_ticker=SOXL` | 403 | the same |
| Massive `GET /v2/reference/news?ticker=INTC&limit=10` | 200 | 10 articles, every one with `insights` |
| Massive `GET /v2/reference/news?ticker=AMD&limit=10` | 200 | 10 articles, every one with `insights` |
| iShares `…/239705/ishares-semiconductor-etf/1467271812596.ajax?fileType=csv&fileName=SOXX_holdings&dataType=fund` | 200 | an HTML page (1.49 MB) under a `text/csv` content type, not the file |
| iShares, the same under the `ishares-phlx-semiconductor-etf` slug | 200 | the same HTML |
| iShares `…/239705/ishares-semiconductor-etf/latest-holdings.csv` | 200 | **the holdings file**: 6,396 bytes, `text/plain` |
| Alpaca `GET /v2/assets/{SOXS,SOXX,TQQQ}` | 200 | asset records |

Because the constituents call was refused, the date-bounded constituents
queries (latest snapshot, SOXL's rows, SMH, history) were not run. The probe
skips them on a refusal by design.

## The iShares file

- **Shape:**
  - Eight preamble lines, then a blank line, the header (line 10), 34 quoted
    rows and a trailing blank line.
  - The preamble opens with `iShares Semiconductor ETF` and
    `Fund Holdings as of,"Oct 22, 2026"`.
  - CSV with LF line ends and no BOM.
  - Columns: `Ticker, Name, Sector, Asset Class, Market Value, Weight (%),
    Notional Value, Quantity, Price, Location, Exchange, Currency, FX Rate,
    Market Currency, Accrual Date`.
- **Freshness:** the file captured on Saturday 10-24 is dated Thursday 10-22.
  The holdings date is one session behind the last close (Friday 10-23). The
  brief must print the "as of" date, and a staleness limit must allow for a
  weekend.
- **Rows:**
  - 30 `Equity` rows.
  - Four cash-and-derivatives rows: `XTSLA` money market 0.06%, `WFFUT` cash
    collateral 0.00%, `IXTZ6` E-mini futures 0.00%, and `USD` cash −0.02%.
  - Weights are percent strings that sum to 100.00. The look-through keeps the
    `Equity` rows; equities are 99.96% of weight.
- **Top ten:**

  | Ticker | Weight | Ticker | Weight |
  |---|---|---|---|
  | AMD | 9.22% | ADI | 4.55% |
  | NVDA | 8.21% | MRVL | 4.51% |
  | INTC | 8.16% | QCOM | 4.33% |
  | MU | 7.63% | KLAC | 3.60% |
  | AVGO | 7.46% | | |
  | TXN | 4.58% | | |

  They sum to 62.25%. The design's "to 60% of weight or 10 lines" rule stops at
  the tenth line.
- **Foreign companies** are listed under their US tickers. `Location` names
  the home country: TSM (Taiwan, 3.25%), SKHY (Korea (South), 2.62%), ASML
  (Netherlands, 1.50%), TSEM (Israel, 1.04%), ASX (Taiwan, 0.90%), UMC
  (Taiwan, 0.61%), ARM (United Kingdom, 0.43%) and STM (France, 0.41%).
  Whether the earnings calendar lists them is S1's question.
- **Cross-check:** Direxion publishes the index's top weights as of 9-30
  (INTC 9.61, AMD 9.29, MU 7.95, NVDA 7.40, AVGO 6.78). They name the same
  five companies as SOXX's top five three weeks later, which is consistent
  with SOXX tracking SOXL's index. The fund registry PR confirms the shared
  index on the issuers' pages.

## Leverage cannot be read from the broker

| Fund | Alpaca's name | Long / short margin |
|---|---|---|
| SOXL (+3x, `asset_soxl.json`, 10-02) | Direxion Daily Semiconductor Bull 3X ETF | 75 / 90 |
| SOXS (−3x) | Direxion Daily Semiconductor Bear 3X ETF | 100 / 100 |
| TQQQ (+3x) | ProShares UltraPro QQQ | 75 / 100 |
| SOXX (1x) | iShares Semiconductor ETF | 30 / 30 |

- TQQQ's name carries no "3X".
- The margins give no clean factor: two +3x funds show 75, and the −3x fund
  shows 100.
- So the leverage factor comes from the repo's fund registry (design §3).
  The broker name is only a cross-check, which a disagreement turns off.

## Sentiment labels

Every article in both news captures carries `insights`. Each is a list of
`{ticker, sentiment, sentiment_reasoning}`, and `sentiment` is one of
`positive`, `neutral` or `negative`.
- **INTC's 10 articles** (10-21 to 10-23) label INTC 3 positive, 6 neutral,
  1 negative, and name 28 tickers in all.
- **AMD's 10 articles** (10-23 to 10-24) label AMD 2 positive, 4 neutral,
  4 negative, and name 34 tickers.

`sentiment_reasoning` is the vendor's own model prose. The design counts
labels and drops that text at the boundary.

## What this changes in the design

- **§2's decision rule picks iShares.** The working URL is
  `latest-holdings.csv`. The ajax URL the research expected returns a web page.
- **§9's toggle defaults to `ishares`.** Its Massive status reads "refused" on
  this plan.
- **The staleness limit** for iShares holdings allows a weekend.
  - On Saturday 10-24 the file was two days old: dated Thursday 10-22, one
    session behind Friday's close.
  - The weekday lag was not observed.
  - If the lag is always one session, the file is up to four days old on a
    Monday, and five after a Monday holiday. The spec's 7-day limit covers
    both.
- **The CSV parser:**
  - skips the preamble up to the `Ticker,` header;
  - strips thousands separators;
  - keeps `Asset Class = Equity`;
  - pins weights as percent: the sum must be 100 ± 5;
  - carries `Location` so foreign listings can be counted apart.
- **Golden tests use the captured file only:**
  `crates/context-sources/tests/fixtures/ishares/soxx_holdings_2026-10-24.csv`.

## Not yet answered

- **S1, the earnings calendar:** whether a 30-day window loses rows against its
  halves, and whether the foreign listings appear. This needs
  `idea_scan_dryrun calendar` deployed first, because the Finnhub key is
  allowed only in the harness's idea-scout mode, whose image has no curl. Its
  scenario is `deploy/runners/paper-run/etf-calendar-probe.sh`.
- **The iShares terms of use** for an automated daily fetch: the operator
  accepted them (2026-10-24: "i'm comfortable with it, why not."). The fetch
  is one file per fund per night (design open decision 1).
