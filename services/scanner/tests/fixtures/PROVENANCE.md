# Scanner fixtures: provenance

Captured from Alpaca's **paper** trading host and its market-data host, never
written by hand (CLAUDE.md: golden fixtures are captured real wire frames).

| File | Captured | Request | Status | How |
|---|---|---|---|---|
| `alpaca/assets_census_2026-10-17.ndjson` | 2026-10-17T03:11:03Z | `GET /v2/assets?status=active&asset_class=us_equity` | 200 | paper-run `assets-census`, run 38997792985 |
| `alpaca/calendar_2026-10-16.json` | 2026-10-17T14:35Z | `GET /v2/calendar?start=2026-10-16&end=2026-10-16` | 200 | paper-run `scanner-windows`, run 39041396213 |
| `alpaca/calendar_2026-11-25_2026-11-30.json` | 2026-10-17T14:35Z | `GET /v2/calendar?start=2026-11-25&end=2026-11-30` | 200 | same run |
| `alpaca/calendar_2026-12-24.json` | 2026-10-17T14:35Z | `GET /v2/calendar?start=2026-12-24&end=2026-12-24` | 200 | same run |
| `alpaca/snapshots_after_close_2026-10-16.json` | 2026-10-17T14:35Z | `GET /v2/stocks/snapshots?symbols=AAPL,SPY,SOXL,NVDA,TSLA&feed=sip` | 200 | same run |
| `alpaca/corporate_actions_splits_2026-10-19.json` | 2026-10-19T14:12Z | data host `GET /v1/corporate-actions?types=reverse_split,forward_split&start=2026-10-19&end=2026-10-19&limit=1000` | 200 | paper-run `ca-frame`, run 39266535098 |
| `alpaca/corporate_actions_splits_2026-10-13_2026-10-20.json` | 2026-10-19T14:12Z | the same with `start=2026-10-13&end=2026-10-20` | 200 | same run |
| `massive/snapshot_premarket_2026-10-19.json` | 2026-10-19T13:21:16Z | Massive `GET /v2/snapshot/locale/us/markets/stocks/tickers?tickers=AAPL,SOXL,SPY,NVDA,TSLA` | 200 | paper-run `massive-snapshot`, run 39259289846 |
| `massive/snapshot_after_close_2026-10-19.json` | 2026-10-19T22:44:01Z | the same with `tickers=AAPL,TSLA,SOXL,NVDA,SPY` | 200 | paper-run `massive-close`, run 39336979388 |
| `massive/snapshot_split_exdate_2026-10-19.json` | 2026-10-19T22:46:54Z | the same with `tickers=AMTD,CAPS,OBAI,FRGT,GP` | 200 | paper-run `massive-split`, run 39337306717 |

`assets_census_2026-10-17.ndjson` holds 18 of that response's asset objects
(14,409 on the first run, 03:09Z), one per line, each exactly as sent: the list was split only at the
`},{` between objects, and each line's sha256 was printed on the host and
matched against this file before it was committed. The 18 were chosen to
cover every kind the scanner's universe rule excludes (`universe::non_equity`)
and the equities whose names say "units" or "right" that it must keep.

The `scanner-windows` bodies (#227) are whole responses, each exactly as sent:
the host printed each body on one line with the sha256 of its own bytes, and
every file here matched that sha256 before it was committed. They were taken
on a Saturday, so the snapshot is Friday 2026-10-16 as it stood at the end of
after-hours: `dailyBar.c` is the official closing print (AAPL 343.46, the
16:00:00 closing cross), `dailyBar.v` is the whole 04:00-20:00 day, and
`latestTrade` is an after-hours trade (AAPL 342.62 at 19:59:44 ET), except
on the Arca-tape names (SOXL, SPY), whose latest is the official-close message
(condition `M`) sent at 20:00:00 ET. The calendar ranges hold a full day,
Thanksgiving (absent), the early close after it (`close` 13:00,
`session_close` 1700) and Christmas Eve's early close.

The `ca-frame` bodies (F-41) are whole responses, each exactly as sent and
checked the same way (sha256 of the body plus the newline the log adds:
`e9a6d9ab…1f45b` for the one-day query, 1,786 bytes; `c85b1e29…07d84` for the
week, 3,995 bytes). They show that `start`/`end` select by processing date,
not ex-date: the one-day query for 2026-10-19 also returns WLBMF, whose
ex-date was 2026-10-16 and processing date 2026-10-19. That day's ex-date
splits are AMTD 1:60, CAPS 1:30, FRGT 1:10, GP 1:5, INNI 1:200 and OBAI 1:20.

The `massive` bodies (#228) are whole responses on the operator's Stocks
Starter plan, each exactly as sent and checked the same way: the host printed
the body on one line with the sha256 of the response bytes, and each file here
matched it before it was committed (`c55f587f…2bbc40`, 2,166 bytes;
`0764af86…23eddf9`, 2,462 bytes; `2d77ba2a…ef8a7e76`, 2,216 bytes). Starter is
15 minutes delayed and sends no `lastTrade` or `lastQuote`, so none of them
holds either block. What they show:
- before the open (09:21 ET) `day` is all zeros and `prevDay` is Friday's
  session;
- after the close `day.c` is the close Alpaca's `dailyBar.c` carried in the
  same probe (AAPL 342.94, TSLA 368.06, SOXL 98.65, NVDA 217.09, SPY 766.48),
  and `prevDay.c` its `prevDailyBar.c`;
- on a split's ex-date `prevDay` is already on today's share basis (AMTD
  29.874 where Alpaca's unadjusted close was 0.4979, a 1:60 reverse split);
- volumes arrive as exponent-form fractions (`5.9946368513045e+07`).
