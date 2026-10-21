# Epic #254 on the paper host, 2026-10-21: a strategy brief on a stock outside the registry (WORX), end to end

**Trigger:** the operator's own brief from `/factory`, 13:02:38Z, on WORX,
which is not in `instruments.yaml`. Objective: "Identify a momentum based
trading strategy that works with opening range breakout. buys dips near vwap
and sell at closing."
**Host:** `capybara-paper`, every service on `2095b0c` (main `77e9df7`'s
tree). Every read is read-only, and nothing was sent.
**Reads:**
- devbox-diagnostics runs 39608551617 (history-loader) and 39608557697
  (feed-handlers), 13:30Z, and 39609795147 (stored bars and prints, 13:38Z);
- paper-run `followed-check`, run 39608636424 (13:30Z), and `s5-bars`, run
  39609825457 (13:39Z).

## S1/S3: the brief follows the stock (#258)

`GET /followed-equities` at 13:30:44Z:

```
{"equities":[{"instrument_id":"WORX.US","followed_by":"johnathon.fox@gmail.com","reason":"brief","followed_at":"2026-10-21T13:02:38.203828+00:00","history_state":"loaded"}],"cap":20}
```

The brief's creation followed WORX in the same transaction (`reason: brief`,
the same instant). The brief was made long only: WORX is not shortable
(SB-2).

## S2: following it loads its history (#257)

- The history loader (`backfill --load-followed --max-equities 3 --resume
  --days 1095`, every 10 minutes) brought WORX's history in by 13:30Z. Its
  13:30Z run logged:
  ```
  {"timestamp":"2026-10-21T13:30:01.071259Z","level":"INFO","fields":{"message":"history loader: no followed equity is missing its history"},"target":"backfill"}
  ```
- `history_state` reads `loaded`.
- The 13:10Z run (job `history-loader-29876470`) was the one that loaded it.
  It took 14 s, where the 13:20Z and 13:30Z runs took 3 s each. Its own log
  was not read (diagnostics prints only the newest job's), so the load is
  inferred from timing: a brief is claimed only once its stock reads
  `loaded`, and this one finished at 13:11:13Z (next section).

## S3/S4: the agents author, register and gate it (#258, #259)

The brief, as `GET /briefs` returned it at 13:30:44Z:

```
"instrument_id":"WORX.US","long_only":true,"strategy_id":"worx-us-e8ca","status":"done","attempts":1,
"created_at":"2026-10-21T13:02:38.203828+00:00","finished_at":"2026-10-21T13:11:13.236827+00:00","cost_usd":"0.1265054",
"latest":{"strategy_id":"worx-us-e8ca","version":1,"status":"rejected","verdict":"Fail","violations":["SharpeBelowMin"],"active":false}
```

- The brief waited for WORX's history, then the agents ran. Version 1 of
  `worx-us-e8ca` was registered.
- core-api's gate judged it on WORX's stored history and refused it on Sharpe
  (`SharpeBelowMin`). The verdict was not on too little history, so the
  year-of-history rule (`PROMOTION_MIN_HISTORY_DAYS`) was met.
- That is the end-to-end path the S3 and S4 paper boxes ask for: a brief on
  a stock outside the registry, followed, loaded, authored, registered and
  judged. A Fail is a verdict on the strategy, not a fault in the path.
- **Not observed on the host:** the picker's own labels ("not followed, so
  the brief follows it…"). The operator submitted from `/factory`; the
  picker was checked locally on 2026-10-17 (PLAN, S4).

## S5: live bars for the followed stock (#260)

feed-handlers subscribed WORX on the live SIP socket at the next poll after
the follow, with no reconnect:

```
{"timestamp":"2026-10-21T13:02:59.719943Z","level":"INFO","fields":{"message":"followed equities: the set changed","followed":"{\"WORX\"}"},"target":"feed_handlers::followed"}
{"timestamp":"2026-10-21T13:02:59.870235Z","level":"INFO","fields":{"message":"followed equities: subscription changed","subscribed":"[\"WORX\"]","unsubscribed":"[]","followed":1},"target":"feed_handlers::stream"}
```

- `GET /feeds` lists `"followed_ids":["WORX.US"]` beside the registry's five.
- `GET /marketdata/feeds` shows 707 WORX.US trades in the 15-minute window
  at 13:30:44Z.

**The stored live bars equal Alpaca's own SIP bars.** Each minute's volume
and trade count, stored (`md_bars_1m`) against Alpaca's REST bars
(`/v2/stocks/WORX/bars?timeframe=1Min&feed=sip`):

| Minute (Z) | Stored volume / trades | Alpaca volume / trades |
|---|---|---|
| 13:31 | 33,352 / 199 | 33,352 / 199 |
| 13:32 | 52,895 / 184 | 52,895 / 184 |
| 13:33 | 12,203 / 93 | 12,203 / 93 |
| 13:34 | 19,570 / 118 | 19,570 / 118 |
| 13:35 | 11,394 / 81 | 11,394 / 81 |
| 13:36 | 24,829 / 159 | 24,829 / 159 |
| 13:37 | 6,967 / 71 | 6,967 / 71 |

- 7 of 7 complete minutes match exactly. 13:38Z had not closed when the
  stored side was read, so it is left out.
- The read compares volume and trade count. Open, high, low and close were
  not compared.

**Still open for S5:** the reconnect measured with the followed set at its
cap (20). Only one stock is followed.

## Not covered: S6 (#261)

A bot opening a followed equity needs an approved strategy on one, and
WORX's was refused. That live run waits for an approved version.
