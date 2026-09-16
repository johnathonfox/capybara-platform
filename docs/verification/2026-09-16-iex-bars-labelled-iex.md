# Live IEX bars are labelled IEX (#89) — verified 2026-09-16

## Defect
`feed-handlers` stamped `Source::ALPACA_SIP` on every equity trade whatever
`ALPACA_DATA_FEED` said, and the default feed is IEX. `tools/backfill` writes
real SIP minutes under the same ordinal, so `md_bars_1m` could not tell a
backtest's tape from a live bot's (the F-3 finding).

## Fix
- `market.v1.Source` gains `ALPACA_IEX = 9` (additive; lock updated).
- `EquityFeed` (`ALPACA_DATA_FEED`: `iex` | `sip` | `delayed_sip`, anything
  else refused) names the stream URL, the `Source`, and the REST gap
  backfill's explicit `feed` parameter.
- `tools/backfill` sends `feed=sip` for equities instead of relying on the
  plan default.

## Evidence
**The two tapes really differ, and the backfill default is SIP.** AAPL 1m
bars, 2026-09-15 04:00–08:00 ET, data API:

| request       | bars | volume  |
|---------------|------|---------|
| no `feed`     | 191  | 240716  |
| `feed=sip`    | 191  | 240716  |
| `feed=iex`    | 0    | 0       |

**Live, on k3d.** Image `capybara_feed-handlers:iex89-1789589394`
(`sha256:0e458b21…`, confirmed as the running pod's `imageID`), stream URL
`wss://stream.data.alpaca.markets/v2/iex`, rolled out 16:11 ET. `md_bars_1m`:

```
16:07|SOXS.US|1|57     <- old image, IEX stream filed as SIP
16:09|SOXS.US|1|100
16:11|SOXS.US|9|71     <- new image, filed as ALPACA_IEX
```

## Reader impact
Every reader goes through `marketdata_store::fetch_bars`. With `source: None`
its `DISTINCT ON (ts_open_ns) … ORDER BY source` keeps the lowest ordinal, so
where SIP backfill and live IEX both cover a minute the SIP row wins; pinning
`PROMOTION_BACKTEST_BAR_SOURCE=1` or `9` now selects one tape. Rows written
before this change keep their `1` label — history is not rewritten.

Not in scope: `tools/replay` still stamps `alpaca` captures as SIP (#112).
