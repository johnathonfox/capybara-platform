# The SIP blocker on F-3's bot half was stale — entitlement verified, feed switched

**Date:** 2026-09-30. Alpaca **paper** account, credentials from the repo's
`.env`. **No orders were placed.** Every call below is read-only market data;
nothing touched the trading API except one `/v2/clock` read.

## Why

`docs/verification/2026-09-16-f3-premarket-bot-half.md` closed with F-3's bot
half blocked on the equity feed: feed-handlers defaults to IEX, IEX keeps
08:00–17:00 ET hours, and `md_bars_1m` accordingly held **0 SOXL bars
04:00–08:00 on every live day from 2026-08-18**. It concluded "needs SIP, not
more mornings", and read `.env`'s note — `ALPACA_DATA_FEED=iex   # sip after
the Algo Trader Plus upgrade` — as meaning the upgrade had not happened.

That note was stale. The scanner has run `SCANNER_DATA_FEED=sip` since
2026-08-18, which is an entitlement the platform was already relying on.

## 1. Historical bars — REST

AAPL, 1m, **2026-09-29 04:00–08:00 ET** (`08:00Z`–`12:00Z`), same key, feed the
only variable:

| `feed=` | bars | first | last |
|---|---|---|---|
| `iex` | **0** | — | — |
| `sip` | **187** | 2026-09-29T08:00:00Z | 2026-09-29T12:00:00Z |

## 2. Both stream endpoints authenticate

`wss://stream.data.alpaca.markets/v2/{iex,sip}`, same credentials:

```
iex: hello=[{"T":"success","msg":"connected"}] auth=[{"T":"success","msg":"authenticated"}]
sip: hello=[{"T":"success","msg":"connected"}] auth=[{"T":"success","msg":"authenticated"}]
```

An authenticated SIP socket is not proof of SIP *data*, which is why §3 exists.

## 3. Live after-hours, both feeds at once — the decisive one

Run **19:33:12–19:34:14 ET**, inside the after-hours session (the 16:00–20:00
window; `/v2/clock` `is_open:false`, `next_open` 2026-10-01T09:30-04:00). Both
sockets open concurrently, subscribed to `trades` for the same three symbols
for 62 seconds:

| feed | SOXL | AAPL | SPY |
|---|---|---|---|
| `iex` | **0** | **0** | **0** |
| `sip` | **40** | 16 | 21 |

This is the exact failure the 09-16 run hit, reproduced in one minute rather
than one morning, and it lands on **SOXL** — the F-3 vehicle instrument —
during an extended session. IEX is not slow here; it is closed.

Incidentally answered: **two concurrent data connections on this plan are
fine.** Both sockets streamed simultaneously throughout, so a verification rig
does not have to contend with feed-handlers for the one connection.

## 4. What changed

`deploy/k8s/overlays/local/kustomization.yaml` — `ALPACA_DATA_FEED=sip`, and
the local `.env` likewise (gitignored, so it is not in the diff).

One knob moves both paths, deliberately: `ws_url` derives from `feed.path()`
and the REST backfill from `EquityFeed::data_feed()`
(`services/feed-handlers/src/config.rs`). Nothing sets `ALPACA_STREAM_URL`
anywhere in `deploy/`, so nothing overrides the derived URL and no override
can silently point the socket at a tape different from the one labelling the
bars.

**This is a market-data spine change, not a display one.** The scanner comment
in that overlay warns that `ALPACA_DATA_FEED` re-points feed-handlers' live
socket and that a display feature must not be able to do that. That reasoning
still holds and the two knobs stay separate; the spine moved on its own
evidence, not as a side effect of arming the scanner.

## 5. On the cluster, end to end — equity bars after 17:00 ET

Applied to k3d at 19:37 ET and verified through the whole spine, inside the
same after-hours session.

**Not** `kubectl apply -k`: hand-applying the overlay resets every image to
`:dev`. Instead the overlay was rendered, the single ConfigMap it produced
(`trading-config-699hfgdm5g`) applied on its own, and `feed-handlers` and
`scanner` repointed at it. The rendered ConfigMap differs from the live one by
**exactly one key** (`ALPACA_DATA_FEED=sip`, diffed before applying), so
nothing unrelated rode along, and `feed-handlers` kept its image
(`tilt-b65a66914baebd2c`). Only those two deployments moved: feed-handlers is
the sole behavioural consumer, and the scanner reads the var only as an unused
fallback behind `SCANNER_DATA_FEED` and for a coverage warning.

feed-handlers on restart: `feed handler starting … url:
wss://stream.data.alpaca.markets/v2/sip`, then `feed authenticated and
subscribed, symbol_count: 5`.

`md_bars_1m`, 19:39 ET, `source = 1` (`AlpacaSip`):

| instrument | bars | last | trades |
|---|---|---|---|
| `SOXL.US` | 3 | 19:39 ET | 475 |
| `SOXS.US` | 3 | 19:39 ET | 218 |
| `SPY.US` | 3 | 19:39 ET | 102 |
| `AAPL.US` | 3 | 19:39 ET | 80 |
| `MSFT.US` | 3 | 19:39 ET | 50 |

**That column has been 0 on every live day since 2026-08-18.** These are the
first equity bars this platform has ingested after 17:00 ET.

And they reach the strategy: `bot-runtime-soxl-long-only`'s
`bot_bars_accepted_total` went **61 → 63 across 19:46:41–19:48:41**, one per
minute, with no pod restart. SIP → feed-handlers → Redpanda → consolidator →
interpreter, outside regular hours, for the first time.

**No signal fired tonight, and that is expected.** v70 evaluates on 15m
bar close and the feed came up at 19:37, so only ~11 one-minute bars existed
before the 20:00 session end — `bot_timeframe_bars_total` stayed at 8. The
pre-market session is 04:00–09:30, about 22 full 15m buckets, which is the
run that can actually exercise the three open items.

## 6. The gap this closes beyond F-3

`tools/backfill` writes real SIP minutes into the same `md_bars_1m` that the
1095-day promotion backtest reads. With the live feed on IEX, an `extended`
spec was **judged on a pre-market tape the live bot could never receive** —
v70's vehicle, v42, earned its "15 pre-market entries" on exactly that input.
Live and backfilled minutes now come from the same tape.

Provenance stays honest either way since `#89`: IEX trades are stamped
`Source::AlpacaIex`, SIP `Source::AlpacaSip`. Note the consequence for reading
history — bars written **before** this change under the IEX default carry
`AlpacaIex`, and everything after carries `AlpacaSip`, so a query spanning
2026-09-30 sees the boundary and should.

## Not verified here

- **None of F-3's three open items.** No bot order was routed, no stale bot
  order was swept, no exit was missed and re-armed. This run proves the bot can
  now *see* an extended session; it does not prove it *trades* one. That needs
  the pre-market window, scheduled for 03:50 ET 2026-10-01.
- **The `local` overlay only.** `devbox`, `livebox`, `ci` and `prod` still take
  the IEX default. Whether the paper host should follow is an operator call, not
  something to inherit silently — the same reasoning the scanner comment makes.
- Whether SIP volume changes any *gate verdict*. The backtest already read SIP
  minutes; this aligns the live feed to it, and should not move a backtest.
- The 2026-08-18 → 2026-09-30 stretch of `md_bars_1m` is still IEX-shaped and
  still labelled `AlpacaIex`. Nothing backfills it here.

## Account

**My footprint is zero** — no order was placed, modified or cancelled; this was
read-only market data plus one `/v2/clock` call and a config rollout.

**The account is not flat, and none of it is mine.** At 19:49 ET it holds
`SOXS 9` (`qty_available 0`) behind one open `sell stop` for 9, both belonging
to the k3d `soxs-intraday-mean-reversion` bot. The position is guarded, which
is the state it should be in. Equity unchanged by anything here.
