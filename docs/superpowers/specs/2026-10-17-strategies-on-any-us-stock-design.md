# Strategies on any US stock: design

**Status:** design 2026-10-17. **Approved by the operator the same day, all
five decisions as recommended** ("approved as recommended"). Recorded as
DECISIONS 23. Epic #254, tickets #255 (S0) to #261 (S6). Nothing is built
yet. The CLAUDE.md conventions line changes with S6, when the order path
does, so it never states a rule the code does not hold.

**Prompted by:** the operator, 2026-10-17: "update the instrument picker in the
strategy page so i can search for tickers to make a strategy on, as opposed to
a dropdown". Of three options, they chose "bots trade any stock" over a
search box limited to the registry, or adding tickers to the registry one PR
at a time.

## The problem

The brief form's dropdown lists the instrument registry, and that list is
the whole of what a strategy can trade: `AAPL.US SPY.US SOXL.US SOXS.US
MSFT.US BTC-USD.X ETH-USD.X`. A search box would only search those seven.
What stops a strategy on any other stock is not the picker. It is four
gates and one gap, mapped on 2026-10-17:

| # | Where | What it does today |
|---|---|---|
| 1 | `contracts::brief_ops::check_new_brief` (`crates/contracts/src/brief_ops.rs:268-274`) | Refuses a `SYM.US` brief as `synthetic_instrument`. The web-ui's server function runs the same check (`services/web-ui/src/api.rs:3961-3974`). |
| 2 | Market data: `feed-handlers::config::demanded_symbols` (`services/feed-handlers/src/config.rs:338-344`) and the Alpaca normalizers (`crates/marketdata/src/alpaca.rs:182-185`) | Subscribe only registry equities, computed once at boot from the compiled-in registry. A print for any other symbol is dropped (`feed_unknown_symbol_total`). |
| 3 | History: `tools/backfill` (`main.rs:233-244`) and `tools/gap-stats` (`main.rs:28-42`) | Load and measure registry equities only. `--instrument XYZ.US` fails "not in the instrument registry". |
| 4 | Order path: `may_open_unregistered_equity` (`services/core-api/src/submit/http.rs:1256-1258`) | DECISIONS 20: only a human principal may open a `SYM.US`. A bot's open is refused `NotTradable` (`risk/validate.rs:250-291`). |
| gap | Overnight-gap gate (`submit/gap_check.rs:10-13`, `http.rs:998-1057`) | No statistic means `Unknown`, which lets the order through for every principal. BACKLOG `F-21` accepted that "because they are human-only". Once bots trade them, a bot entry would go unchecked. |

What already accepts any stock, unchanged:
- The spec format: `universe.symbols` is only pattern-checked (`strategy_spec_v0.2.schema.json:121`).
- Register, activation and strategy-controller (no registry lookup).
- bot-runtime: it takes the universe from the spec, filters bars by it, and has no registry lookup.
- The backtester.
- Risk's crypto/equity branching (`registry.instrument()` gives `UsEquity` for a `SYM.US`).
- The shortable lookup.
- Closes, flatten and panic, which pass for synthetic ids.

So the work is mostly the data, not the trading. A bot on an arbitrary stock
today would start and sit idle: no live bars, no warm-up, and core-api would
refuse its first order.

## The design: followed equities

A runtime set of **followed equities**: `SYM.US` ids, outside the registry,
that the platform streams, stores and measures as if they were registered.
- **Identity:** still DECISIONS 20's pure rule (`synthetic_equity_id`), with
  no new registry entries and no I/O on exit paths.
- **Ownership:** core-api owns the set (a Postgres table). Every other
  service reads it.
- **Crypto stays registry-only.**

The life of a followed equity:
1. **Followed.** An admin writes a brief on `NVDA`, or adds it by hand.
   - core-api checks Alpaca's asset (active, tradable, `us_equity`), failing
     closed through the existing `risk::asset` cache.
   - It checks the set is under its cap.
   - It records `NVDA.US` as followed and the brief as **waiting for
     history**.
2. **History.** A loader backfills 3 years of SIP minutes (measured: under a
   minute per equity, `docs/verification/2026-10-09-f21-gap-stats-in-cluster.md`).
   Then gap-stats measures it.
3. **Authored.** The brief worker claims a brief only once its instrument has
   the gate's minimum bars, so a brief never fails at $0 for missing
   history. The agents author, and core-api's gate backtests, exactly as
   for a registry instrument.
4. **Streamed.** feed-handlers pick the set up at runtime and subscribe the
   symbol on the live SIP socket. The normalizer files its prints under
   `NVDA.US`, and the consolidator makes bars (it never filtered).
5. **Traded.** An admin activates the approved version. bot-runtime warms up
   from `md_bars_1m` and trades through the one order path. core-api lets a
   bot open a followed `SYM.US` and no other.
6. **Unfollowed.** An admin may remove an equity only when nothing holds
   it: no open brief, no approved or active version, and no position or open
   order. Stored bars are kept (`md_bars_1m` is never dropped, F-24).

## Decisions for the operator

Each has a recommendation.

**D1. Decision 23, amending 20.** Proposed text:
> **Bots may trade followed US equities.** A `SYM.US` id outside the registry
> may be followed: core-api checks Alpaca's asset (active, tradable,
> us_equity) and the cap, then the platform streams, stores and measures it
> like a registry equity. A bot or service principal may open a position
> only in a registry instrument or a followed equity, behind the same cached
> asset lookup, failing closed. Human orders keep decision 20's any-`SYM.US`
> rule; crypto stays registry-only; closes, flatten and panic never consult
> the set.

The CLAUDE.md conventions line changes from "human-submitted orders only"
to "human orders, or bots on followed equities (DECISIONS 23)".

**D2. The gap gate fails closed for bots on followed equities.**
Recommended. With gap-stats covering the set there is a statistic to read.
A bot entry on a followed equity with no `Known` statistic is refused, and
counted. Registry instruments and human orders keep today's behaviour.

**D3. A cap on the set.** Recommended: 20, from config.
- Load on the one SIP socket scales with symbols: 5 symbols' closing hour
  was 552k prints, about 153/s (F-36).
- The reconnect backfill walks every symbol in turn before reading live
  frames (`stream.rs:194-218`).
- The consolidator's checkpoint holds about 130 instruments per partition
  (`checkpoint.rs:136-140`).

20 keeps each of these well inside measured ground, and raising it is a
config change after a paper measurement.

**D4. Short history.** A stock listed last year has under 3 years of bars.
Today the gate gives a verdict on whatever exists, down to 500 minutes, and
says nothing. That silently breaks the equal-depth comparisons the 3-year
window exists for (base `kustomization.yaml:114-125`). Recommended: the gate
refuses a pass when stored history covers under one year of the lookback,
and records the span it used on every verdict.

**D5. Arming.** Recommended: a new flag, `BOT_FOLLOWED_EQUITIES`.
- Off in base; on in devbox (paper); off in livebox, which stays disarmed
  and paper-default.
- `check_overlay_policy.py` pins it like the other arming flags.

## The work

Slices in delivery order. Each is one PR with its own tests, and the
order-path slices also get a live paper run (CLAUDE.md).

**S0. Independent fixes, shippable now.**
- `agent-runner/src/factory/bars.rs:75` picks the bar session with
  `registry.get`, so a non-registry equity would be pre-checked on
  extended-hours bars while core-api's gate uses the spec's session
  (`backtest_gate.rs:270`). Read the spec's asset class and sessions, as the
  gate does.
- bot-runtime's warm-up logs "seeded" with `raw_bars=0` and stays cold
  silently (`warmup.rs:224-242`); make it a WARN.

**S1. The followed set and a universe search** (core-api, contracts).
- A `followed_equities` table, plus admin routes to list, add and remove,
  with the D3 cap and the D1 asset check.
- `GET /universe/search?q=` over `universe_facts`: about 13k tradable US
  stocks, with symbol, exchange, type, cap tier and ADV20. It returns the
  registry instruments too, each with whether it is in the registry,
  followed (and its history state), or neither.
- Reads only; no vendor call.

**S2. History for followed equities** (backfill, gap-stats, deploy).
- `backfill` accepts a followed `SYM.US`, and `--equities` covers the
  registry plus the set.
- A loader fills a newly followed equity within minutes. Recommended: a
  short CronJob that loads only "followed, no history yet", so no new RBAC
  is needed.
- gap-stats measures the set.
- core-api reports each equity's history state to S1's route.

**S3. Briefs on followed equities** (contracts, core-api, agent-runner).
- `check_new_brief` accepts a `SYM.US` equity and follows it.
- A brief waits while its equity's history loads, and expires if it never
  arrives.
- The worker claims only briefs whose instrument has the gate's minimum.
- D4's history rule in the gate.
- **Activation is refused for a non-registry instrument until S5 ships**,
  so nothing can activate a bot that would sit idle or be refused.

**S4. The picker** (web-ui). This is the operator's original ask.
- A search box over S1's route replaces the dropdown. Typing `nv` lists
  NVDA, NVO and so on.
- Each result says what a brief on it will do: in the registry (ready),
  followed (history loaded, or loading), or not followed (a brief follows
  it and loads about a minute of history first).
- Crypto pairs still come from the registry.

**After S1 to S4, the operator can author and backtest strategies on any
stock.** The rest is running them.

**S5. Streaming followed equities** (feed-handlers, marketdata).
- feed-handlers poll the set (from core-api) and subscribe or unsubscribe on
  the live socket without a restart. Alpaca's stream takes `subscribe`
  messages mid-session.
- The Alpaca equity normalizer files a subscribed non-registry symbol
  under its `SYM.US`, as `resolve_broker` already does for the order
  stream. Registry symbols resolve exactly as today, so the existing golden
  fixtures stand. A new fixture is captured for a non-registry symbol.
- Probes and `/feeds` list the set.

**S6. Bots open followed equities** (core-api order path).
- `may_open_unregistered_equity` lets a bot or service principal open a
  followed `SYM.US` under `BOT_FOLLOWED_EQUITIES`, and nothing else.
- D2's gap rule.
- Lift S3's activation hold.
- DECISIONS 23, the CLAUDE.md line, and BACKLOG `F-21`'s note.
- **Live paper run:** follow a non-registry stock, load its history, brief
  it, approve it, and activate it. The bot then opens one bracket-protected
  position through the one order path, the legs are seen at Alpaca, and it
  closes to 0/0. Verification record.

## What stands

- Principles 1 and 2: agents only author; every order goes gateway → OMS →
  risk → Alpaca.
- Principle 6: broker-side brackets on every bot position, unchanged.
- Principle 7: paper default, and livebox disarmed.
- Principle 8: one interpreter.
- Crypto registry-only.
- The registry itself: it stays the source for crypto and the
  canonical equities, and its ids are unchanged.

## What this does not fix

- **Equity quotes on the stream.** Every equity quote, registry or not,
  comes from Alpaca's REST latest quote today
  (`core-api/src/quote_view.rs:87-136`). Unchanged.
- **Market data for the agents.** The agents still see no bars or news when
  authoring (`pipeline/stages/analyst.rs:34`), for any instrument. idea-scout's
  context builder is the pattern if that is wanted later.
- **Strategies on more than one instrument.** Warm-up seeds the first symbol
  only (`driver.rs:531`), and the gate backtests one symbol. Unchanged.
