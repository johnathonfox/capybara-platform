# `F-25`: live SIP bars against Alpaca's REST bars, first night: 92.7% exact, the rest short of prints

**Run:** the `gap-stats` CronJob's scheduled run of 2026-10-14 20:40 ET
(`gap-stats-29867080`, image `eb579cc`, 11 s, Complete). Read from its
`backfill` container with `devbox-diagnostics` (service `gap-stats`), run
[38663800875](https://github.com/johnathonfox/capybara-platform/actions/runs/38663800875).
**Host:** `capybara-paper` (devbox overlay, `ALPACA_DATA_FEED=sip` since the
deploy of `7709032`, which ended 16:29:39Z on 2026-10-14).

No order was sent.

**Verdict: not verified.** Live bars equal Alpaca's in 2,000 of 2,158 compared
minutes. Every differing minute logged has fewer prints than Alpaca's bar,
never more. That rules out the condition table (`F-25` part 1) as the cause,
and it is not a failure of the deduplication (part 2). It is a separate
defect: prints that do not reach their bar. Filed as BACKLOG `F-36`. `F-25`'s
heading and PLAN's comparison box stay as they were.

## What the comparison does

`backfill --resume` reads Alpaca's REST SIP bars a page at a time. For each
page, `compare::Tally` reads the consolidator's own bars stored for the same
minutes (`emitted_trade_count IS NOT NULL`) and compares every field by value.
The comparison is read-only: the backfill writes with `ON CONFLICT DO
NOTHING`, so a live bar stays as built.

This run resumed from 2026-10-12T23:59Z, a day before the newest
backfill-written minute. Live SIP bars exist from the switch (about 16:30Z on
2026-10-14) to the end of extended hours (24:00Z). So `compared` is that
afternoon and evening, and `rest_only` is everything before it.

## The tally

| Instrument | compared | matched | differed | rest_only | live_only |
|---|---|---|---|---|---|
| AAPL.US | 425 | 395 | 30 | 1,284 | 0 |
| SPY.US | 441 | 410 | 31 | 1,330 | 0 |
| SOXL.US | 447 | 413 | 34 | 1,474 | 0 |
| SOXS.US | 447 | 415 | 32 | 1,474 | 0 |
| MSFT.US | 398 | 367 | 31 | 1,183 | 0 |
| **All** | **2,158** | **2,000 (92.7%)** | **158** | | **0** |

`live_only` is 0: no live bar exists for a minute Alpaca has none for. So the
eligibility rule "a minute whose prints set no price or add no volume has no
bar" agrees with Alpaca's everywhere it was tested.

## The logged examples (the first five differing minutes per instrument)

Shown as live/REST.

| Minute (UTC / ET) | AAPL | SPY | SOXL | SOXS | MSFT |
|---|---|---|---|---|---|
| 16:32 / 12:32 | vol 50,298/65,332, n 1,283/1,598 | **low 769.1/769.06**, vol 53,868/59,712, n 1,327/1,465 | vol 354,051/374,488, n 4,473/4,772 | vol 221,149/262,917, n 1,031/1,148 | vol 34,423/36,702, n 888/954 |
| 16:40 / 12:40 | vol 46,590/47,141, n 1,254/1,268 | vol 86,965/90,408, n 1,804/1,868 | vol 289,103/294,656, n 3,664/3,748 | vol 205,175/211,854, n 947/985 | vol 28,808/28,828, n 1,032/1,037 |
| 17:18 / 13:18 | vol 186,528/186,553, n 3,485/3,487 | vol 51,382/52,945, n 1,279/1,316 | vol 65,620/65,974, n 1,051/1,060 | vol 125,715/126,567, n 380/395 | **open 535.95/535.925**, vol 45,974/46,078, n 799/802 |
| 17:22 / 13:22 | vol 83,858/85,285, n 1,824/1,882 | vol 76,556/81,098, n 1,665/1,752 | vol 141,653/143,656, n 1,774/1,819 | vol 117,021/119,889, n 499/518 | vol 27,570/27,811, n 895/912 |
| 17:48 / 13:48 | vol 48,522/110,687, n 2,353/2,731 | vol 64,962/68,154, n 1,267/1,346 | vol 73,924/83,736, n 1,115/1,232 | vol 78,634/79,908, n 313/336 | vol 24,052/25,683, n 690/732 |

What the 25 examples show:

- **Every one is short.** In each, the live bar's volume and trade count are
  below Alpaca's. None is above, and none differs on a price alone.
- **The prices are almost all right.** 23 of 25 agree on open, high, low and
  close. In the other two, the missing prints include the minute's low (SPY
  16:32) or its first eligible print (MSFT 17:18).
- **The same five minutes lead all five lists.** A condition-table error would
  be per symbol and would appear in other minutes too, and could make a bar
  long. A shared minute is an event on the whole stream: a reconnect, a
  restart, or a stall.
- **The shortfall ranges from 2 prints (AAPL 17:18) to 378 (AAPL 17:48).**
  AAPL 17:48 lost 56% of its volume in 14% of its prints, so the missing
  prints included large ones.

## Against the day's restarts

There were 11 deploys on 2026-10-14, each restarting feed-handlers and the
consolidator. Their end times in UTC:
- 16:29:39 (`7709032`, the SIP switch), 16:40:37, 17:18:09 and 17:57;
- 19:05, 20:05, 20:51, 21:09 and 21:43;
- 23:17 and 23:30.

The current feed-handlers pod (from the 23:30 deploy) started at
23:29:50.018Z. It was subscribed to SIP by 23:29:50.434Z, with no
connection-limit refusal.

- **16:40 and 17:18** are deploy minutes.
- **16:32** is 2.5 minutes after the SIP switch's deploy ended.
- **17:22 and 17:48** match no deploy.

Only five examples per instrument are logged. So about 26 differing minutes
per instrument are not named, and the 10 deploys after the switch cannot be
matched against all 30. The pods from those deploys are gone, so their
reconnect and restart lines are gone too.

## How a print can miss its bar (from the code)

1. **No grace at the minute's end.** `Aggregator::observe`
   (`crates/marketdata/src/bars.rs`) closes a minute on the next minute's
   first print. The consolidator's 10 s flush (`aggregate.rs`) closes it at
   the first tick after it has elapsed. A print for the minute that arrives
   later is refused (`AlreadyEmitted`, counted in
   `consolidator_trades_already_emitted_total`), though md_trades stores it.
2. **A stream reconnect.** feed-handlers fetches the disconnect window over
   REST and produces it before the new session's first frame. If the minute
   closed while the feed was away, those prints reach md_trades but not the
   bar. `services/feed-handlers/src/backfill.rs` documents this as "Not
   repaired". A reconnect hits every symbol in the same minute, as these
   examples do.
3. **A feed-handlers restart.** The new process starts with an empty
   `GapTracker`, so nothing fetches what the old pod missed. The rolling
   update overlaps the two pods (the new one subscribed in 0.4 s above), and
   the aggregator dedupes the overlap. So this should lose nothing while a
   second market-data socket is free (`F-15`: the account allows two). Not
   ruled out for each of the 14th's deploys.

Nothing re-derives a stored bar from md_trades except a vendor correction
(`services/consolidator/src/corrections.rs`). The nightly backfill cannot
replace a live bar either. So a short live bar stays short in storage, and
storage is what gap-stats, backtests, the factory and bot warm-up read.

## Next

The comparison now classes every differing minute two ways, and lists them
by time (up to 120 per instrument):
- **By direction:** `short`, `long`, `price_only`, `mixed`.
- **By what md_trades holds for it**, counted as a stored bar counts its
  prints:
  - `stored_beyond_bar`: more than the live bar folded. The prints arrived
    after the bar closed, as in causes 1 and 2.
  - `stored_as_bar`: as many. They never arrived, as in cause 3, or a stall
    upstream.
  - `stored_below_bar`.

The run of 2026-10-15 20:40 ET resumes a day before its newest
backfill-written minute. So it compares the 14th's live minutes again, as
well as the 15th's, and classes both. That run's split decides `F-36`'s fix.

## Also answered: PLAN `F-21`, "the first scheduled run succeeds"

- **The four weeknight runs since the CronJob was deployed all succeeded:**
  - 2026-10-09: `29859880`;
  - 2026-10-12: `29864200`;
  - 2026-10-13: `29865640`;
  - 2026-10-14: `29867080`.

  The 10-09 run left the job history as the fourth success
  (`successfulJobsHistoryLimit: 3`). There is no failed run, though up to 3
  would be kept.
- **The newest run resumed a day before its newest backfill-written
  minute,** from 2026-10-12T23:59Z, and finished in 11 s.
- **It wrote all five equities:** 752 sessions and 751 gaps each.
