# The operator's own ticket run on the paper host, 2026-10-20: BRZE and SOXL

**Date:** 2026-10-20 (Tuesday), from 13:25Z (09:25 ET, pre-market) to the
close, read again at 20:39Z.
**Host:** `capybara-paper`. The operator placed these orders from the web-ui
order ticket. Every read here is read-only, and this record sent no order.
**Build:** `bce6f4c` at the time of the orders (main run 822, deployed 13:18Z),
and `e0215b5` from 16:06Z.
**Reads:**
- devbox-diagnostics on agent-runner and core-api, read at 13:28Z (log lines
  13:15Z to 13:28Z);
- paper-run `brze-check`, run 39493817536 (20:39Z): Alpaca's positions, open
  orders, BRZE orders nested, fills, and core-api's `/positions`.

The operator, afterwards: "i bought brze, it seemed to work okay".

## What the ticket did

**BRZE: the analyst ask, then a bracket.**
- agent-runner's levels worker claimed ask `la_3299ff5e2cdf42b8a676537d38e4cf4a`
  (BRZE.US, buy) at 13:25:00Z and reported its answer at 13:25:06Z, at a cost
  of $0.014304. core-api's check marked the answer usable.
  ```
  {"timestamp":"2026-10-20T13:25:00.328127Z","level":"INFO","fields":{"message":"levels worker: claimed","id":"la_3299ff5e2cdf42b8a676537d38e4cf4a","instrument":"BRZE.US","side":"buy","remaining_usd":"1.75"},"target":"agent_runner::levels::worker"}
  {"timestamp":"2026-10-20T13:25:06.742029Z","level":"INFO","fields":{"message":"levels worker: answer reported","id":"la_3299ff5e2cdf42b8a676537d38e4cf4a","cost_usd":"0.014304"},"target":"agent_runner::levels::worker"}
  ```
- At 13:25:30Z the order reached Alpaca as a bracket:
  `capy-376a1bd1-cd04-4a46-8cb1-f78b8b608a4b`, buy 1 BRZE, limit 45.45, DAY.
  Both legs were held at Alpaca: take-profit limit 48.47 and stop 43.94, both
  DAY.
- Whether those levels were the analyst's, the rule-based suggestion or typed
  was not read. The answer's own levels are not in these reads.

**SOXL: an ask, no order kept.**
- Ask `la_c9405992f78a48609de51a4989724ec8` (SOXL.US, buy) was claimed at
  13:25:54Z and answered at 13:26:02Z, at a cost of $0.01758.
- Two SOXL orders ended Canceled at 13:26:52Z. core-api's protective sweep
  looked at each, as it does whenever an order ends:
  ```
  {"timestamp":"2026-10-20T13:26:52.497075Z","level":"INFO","fields":{"message":"an order ended on an instrument that may want protection; sweeping it now","client_order_id":"c5ce1ad8-eacf-4443-99db-1287e544357a","instrument_id":"SOXL.US","status":"Canceled"},"target":"core_api::submit::protect"}
  {"timestamp":"2026-10-20T13:26:52.505711Z","level":"INFO","fields":{"message":"an order ended on an instrument that may want protection; sweeping it now","client_order_id":"2164aad2-f844-4404-944f-102c8c2f3e63","instrument_id":"SOXL.US","status":"Canceled"},"target":"core_api::submit::protect"}
  ```
- The SOXL orders' shapes and levels were not read. No SOXL position is
  open at 20:39Z.

## BRZE's final state (20:39Z)

Alpaca, BRZE orders nested, newest first:

| When (Z) | Order | Status |
|---|---|---|
| 13:25:30 | entry, buy 1 limit 45.45 DAY, `order_class: bracket` | **filled 13:31:25.377Z at 45.38** |
| 13:31:25 | take-profit leg, sell 1 limit 48.47 DAY (submitted when the entry filled) | **expired 20:00:42Z** |
| 13:25:30 | stop-loss leg, sell 1 stop 43.94 DAY | **canceled 20:00:42Z** |
| 20:00:44 | `capy-376a1bd1-…-prot-0`, sell 1 stop 43.94 **GTC** (core-api's protective sweep) | **accepted**, expires 2027-01-19 |

- **The entry filled.** The fill activity reads 1 @ 45.38, 13:31:25.377002Z,
  a minute and a half after the open. The limit was 45.45.
- **The bracket's legs were DAY orders, so both ended at the close.** Alpaca
  expired the take-profit and canceled the stop at 20:00:42Z. Neither leg
  filled.
- **Two seconds later, a broker-held GTC stop guards the position.** core-api's
  protective sweep placed a GTC sell stop at the bracket's own stop price,
  43.94, for the 1 share. It is the only open BRZE order. So the position is
  never unprotected overnight (principle 6). The take-profit at 48.47 was not
  re-placed: the sweep places only stops.
- **The position:** Alpaca holds 1 BRZE at 45.38, current 45.50, unrealized
  +$0.12, and `qty_available` 0, because the stop reserves the share.
  core-api's `/positions` (account-wide, as the service principal) shows the
  same: `BRZE.US` 1 @ 45.38. BRZE's previous close was 30.04
  (`lastday_price`), so it traded up 51% on the day. The SIP quote at 20:39Z
  was 45.49 / 45.50.
- **Left working, by the operator's choice.** Nothing was cancelled or closed.

## What this covers, and what it does not

**Covered**, on the paper host, from the operator's own clicks:
- the ticket's "Ask the analyst" path end to end: claimed, answered within
  6 to 8 seconds, cost recorded per ask ($0.014304 and $0.01758, under the
  $0.25 per-ask cap);
- a stock bracket placed from the ticket reached Alpaca with both legs held;
- the entry filled;
- at the close, the DAY legs ended and core-api's sweep put a GTC stop in
  their place within 2 seconds.

**Not covered**, so PLAN's paper boxes stay open:
- **Bracket by default** wants a 1-share *market* bracket from a new ticket,
  then cancelled or closed, and the symbol left flat. This was a *limit*
  bracket, and the position is open by choice.
- **Slices 2-3 (Ask the analyst)** wants the analyst's levels *used* on the
  bracket, then cancel and flat. Whether these levels were the analyst's was
  not read, and the position is open.
- **Slice 1 (rule-based levels)** wants an AAPL limit bracket through
  Suggest → Use → Review → Submit → Cancel, and Suggest for `F`. Not done.
- core-api's `levels_asks` counters read "(none)" at 20:39Z. core-api
  restarted at 16:05Z on the deploy, and those counters are in memory.

Account at 20:39Z, for context (account-wide):
- AAPL 34, with its GTC stop at 325.91;
- AMTD 0.166666667;
- BRZE 1, with the GTC stop above.

Not flat by design: these are the operator's and a bot's positions. This
record placed no order.
