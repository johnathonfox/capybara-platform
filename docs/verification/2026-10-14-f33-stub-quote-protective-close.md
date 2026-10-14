# `F-33`: a stub-sided quote no longer closes a position through the protective path

**Date:** 2026-10-14, 11:25–11:26 ET, regular session.
**Host:** `capybara-paper` (devbox overlay), Alpaca **paper** account.
**Build:** core-api `dbc0f25` (deployed 11:23 ET).
**Driver:** this session, through the `paper-run` job, scenario `f33`
(`deploy/runners/paper-run/f33.sh`), run
[38589197722](https://github.com/johnathonfox/capybara-platform/actions/runs/38589197722),
as the service principal through core-api's own routes.

## What the fix does

`plan::stop_marketability` now refuses to judge a touch wider than
`PROTECTIVE_MAX_SPREAD_BPS` (default 500, clamped to 1–2,000). It returns
`Unchecked(WideQuote)`, so the stop is placed exactly as for a missing or
stale quote, and it is counted.

Before the fix, a stub side read a stop as through. On IEX's captured AAPL
book (bid 0.01, ask 335.99), a long's sell stop at 330 read 329.99 through.
That was inside the band the stub's own spread made (3 × 335.98 = 1,007.94).
In the regular session the sweep and the fill trigger then sent a MARKET close
in place of the stop. A short's buy stop under a stub ask was the mirror.

## What paper can and cannot show

**Cannot.** A stub side cannot be made to appear on the paper host's SIP feed.
The stub case is proven offline instead:
- `plan.rs` units run on the captured IEX frame and its short mirror.
- `protect_sweep_it::a_stub_side_places_the_stop_instead_of_closing_at_market`
  covers the regular session, long and short. Without the bound it sends the
  market close; this was checked.

**Can.** Paper proves the other half: real books are well inside the bound,
so protective stops are still judged exactly as before.

| Step | Book (SIP) | Result |
|---|---|---|
| A: market buy 1 AAPL, `protective_stop_px` 328.43 (5% under the bid) | 345.72 / 345.74 (0.6 bps) | Filled. The fill trigger placed `…-prot-0`, a **stop** sell of 1 at 328.43, `gtc`, `sell_to_close`, `new`. `protective_stop_marketability_unchecked_total` (all reasons): **0 → 0** |
| B: market buy 1 AAPL, `protective_stop_px` 346.87 (a dollar over the ask) | 345.85 / 345.87 | Filled. core-api WARN at 15:25:55: "protective stop level already through the market: closed the protected quantity instead". `…-prot-0` is a **market** sell of 1, filled at 345.86. `protective_stop_through_market_total`: **0 → 1**. Unchecked: **0 → 0** |

- **A:** the stop was judged (not through) and placed as a stop. It was not
  waved through unchecked.
- **B:** the stop was judged through, within the band, and closed by the
  protective path (#165), as before `F-33`.
- **In both, nothing was counted `wide_quote`.**
- `order_submissions` holds both entries, `submitted`.
- Order frames were printed with their sha256 (`f33-a-stop`
  `a359656e…`, `f33-b-close` `bbcf5b8f…`). They are not stored as fixtures:
  nothing reads them that the existing captures do not already cover.

Account left flat: 0 positions, 0 open orders.
