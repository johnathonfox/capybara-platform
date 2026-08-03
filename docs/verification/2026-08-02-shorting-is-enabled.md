# The paper account IS short-enabled — correcting T-BL2 and CLAUDE.md

**2026-08-02. Against the Alpaca *paper* account. Account left flat
(0 positions, 0 open orders), confirmed.**

## What was believed, and why it was wrong

T-BL2 said *"the account cannot open a short (403 `40310000`)"*, and
**CLAUDE.md instructed every verification report to repeat it**. Five documents
did.

The same entry also recorded an "unresolved contradiction": `GET /v2/account`
reported `shorting_enabled: true` while short opens 403'd. Faced with a
disagreement between the account flag and one order rejection, it **trusted the
rejection and filed the flag as suspect** — and then stopped. Whatever the
rejection was, that was the wrong way round: the flag was checkable in one call.

**Two separate refusals were being conflated, and only one of them is
explained.**

- `SOXL` returned the platform's own pre-trade `422 not_shortable`, and `SOXL`
  is `shortable: false` at Alpaca. That is an **asset**-level fact — `SOXL` is
  a 3× leveraged ETF, exactly the kind of instrument that is hard to borrow —
  and it says nothing about the account. Same for every crypto pair.
- The `403 40310000` was recorded against **`AAPL`**, which *is*
  `shortable: true`. That one is **not** explained by asset-level shortability,
  and it does not reproduce today.

**I could not determine why**, and did not want to invent a reason. This
account's order history for 2026-07-20..07-26 contains no `AAPL` order at all —
but that is *inconclusive*, because a submission Alpaca refuses with a 403
never becomes an order record in the first place. So the two live
possibilities are: the account's shorting setting changed between then and now,
or the earlier attempt ran against different credentials (a hazard already on
record — the `mcp__alpaca__*` connector is a different account from the `.env`
paper credentials). Nothing available today distinguishes them.

What is *not* in doubt is the present state, which is what the rules file and
the backlog need to be right about.

## The evidence

Account (`GET /v2/account`, `GET /v2/account/configurations`):

```
status = ACTIVE   account_blocked = False   trading_blocked = False
shorting_enabled = True   multiplier = 4
no_shorting = false       max_margin_multiplier = 4
```

Assets (`GET /v2/assets/{symbol}`):

```
SOXL      tradable=True  shortable=False  etb=False  marginable=True
AAPL      tradable=True  shortable=True   etb=True   marginable=True
SPY       tradable=True  shortable=True   etb=True   marginable=True
BTC/USD   class=crypto   tradable=True    shortable=False  marginable=False
```

A real short-open, submitted and then cancelled:

```
POST /v2/orders {"symbol":"AAPL","qty":"1","side":"sell","type":"market","time_in_force":"day"}
  -> HTTP 200, id 3d34fe6c-…, status "accepted"
DELETE /v2/orders/3d34fe6c-…  -> HTTP 204
open orders: []   positions: []
```

**An account that could not short would have refused that submission.** It did
not.

## What survives from the old claim

**Crypto cannot be shorted at Alpaca.** `BTC/USD` is `shortable: false` and
`marginable: false`. Since CLAUDE.md's live-verification recipe says to *prefer
crypto* (it fills same-session, where equities sit unfilled outside RTH), every
routine live run went through the one asset class that structurally cannot
short — so nothing ever had cause to re-test the account-level claim, and it
sat unchallenged for ten days.

## What this changes

- **CLAUDE.md** no longer tells reports to repeat a false fact. It now records
  that the account is short-enabled and that the limit is per-asset.
- **T-BL2** is corrected. B4-C1 — the SHORT hazard where two covers each buy
  the full short and flip the position long with no protective legs — is
  **schedulable rather than impossible**.
- **PLAN.md**'s short-trading entry no longer says a filled short needs a
  different account.
- The three verification records that repeat the claim carry a correction
  banner. Their bodies are left as written: they are records of what was
  believed at the time, and rewriting them would hide the mistake rather than
  fix it.

## Still not proven

**B4-C1 end to end.** That needs a *filled* short, and a fill needs market
hours — the market was closed when this was resolved (Sunday 19:56 ET; next
open Monday 09:30 ET). The run to do, once RTH is open:

1. Open a short on a `shortable: true` equity (`AAPL`/`SPY`), let it fill.
2. Arm a Close, force an ambiguous outcome (the fault proxy from
   `2026-08-02-close-key-lifecycle-live-paper.md`).
3. Confirm the retry replays the **same** `client_order_id` and that core-api's
   `ON CONFLICT` dedup fires — i.e. that a second full cover is *not* placed.
4. Leave the account flat.

Until that runs, no paper run proves the short path, and the standing warning
in T-BL2 still applies — for a different reason than the one it used to give.

## Method note

The lesson worth keeping is not about Alpaca. **A single rejection became a
standing platform fact, that fact went into the binding rules file, and the
rules file then instructed every future report to repeat it — so five documents
asserted it and none re-tested it.** The account flag disagreed the whole time
and was filed as an "unresolved contradiction" rather than resolved with one
API call.

Note also what the correction did *not* establish: the original `AAPL` 403 is
still unexplained. The temptation was to close that gap with the tidy
asset-level story, which fits `SOXL` and crypto perfectly and does not fit
`AAPL` at all. A correction that overreaches is the same failure again in the
opposite direction.
