# Backlog — known defects and deferred work

Real issues found by review or live verification, deliberately **not** fixed in
the branch that found them. Each entry says what breaks, how it is reached, and
why it was deferred. Nothing here is speculative cleanup — that belongs in
`PLAN.md`.

**Fixed entries are kept, marked `FIXED`, not deleted** — the header used to
say delete, and practice diverged from it because the reasoning in a closed
entry is cited from commit messages and verification records. Keeping them has
a cost this file has already paid once: a live gap sat inside an entry headed
`FIXED` (R-BL2) and went uncounted in a status audit. So: **if an entry is
partly fixed, split it**, and keep the index below true.

## Open

Only genuinely outstanding work. An entry closed today moves to its section
below with a `FIXED` heading; it does not linger here saying "CLOSED", which is
how this file grew three contradictory entries in one session.

| Id | What breaks | Reached by |
|---|---|---|
| `F-3` | **Re-stated 2026-10-16.** All of the code has shipped (R1, R2, R3/R7 and R6 in `docs/superpowers/specs/2026-08-21-extended-hours-execution-spec.md`). What had never run was the BOT half on a live extended session. Three items: a bot entry sent as a marketable extended limit, with its PostFill stop placed; the expiry sweep cancelling a stale bot order by id (`ours > 0`); and the stale-exit reclaim and re-arm after a missed exit. **Item 1 VERIFIED live 2026-10-16 after-hours**, with the bot's extended exit (`docs/verification/2026-10-16-f3-bot-extended-path.md`). **Items 2 and 3 are still unproven live:** both need a miss, and a bot's price is at or through the touch, so nothing missed. Also found 2026-10-16 and fixed in code: R7's deferral judged a bar by its open, so an extended DAILY spec was gated on years in which no stop or take-profit ever filled (below). | Activate an `extended` spec and let it trade out of hours. |
| `F-39` | **The scanner is pre-market only, ranks one way, and knows nothing about what it ranks** (epic #224, issues #225–#235; PLAN has the per-issue boxes). It covered 04:00–09:30 ET only, so the after-hours and regular-session movers a day trader works from were invisible (#227, merged 2026-10-17: a board per window, after-hours ranked by the change since today's close; verified on the paper host 2026-10-19, after-hours changes hand-checked, `docs/verification/2026-10-19-scanner-windows.md`; its after-hours volume column is F-42). Its universe let warrants, units and rights through, and being thin they topped the gap board (#225, fixed in code 2026-10-17; host check due on the next pre-market). It carries no reference data (cap tier, float, ADV20, short interest, filings, halts), so a $50M shell and a mega-cap gap the same on the board. #226 (verified on the paper host 2026-10-17: 13,209 rows) now records the type, cap, shares, SIC, cap tier and ADV20 nightly in `universe_facts` / `facts:universe`. The board does not read them yet (#229, #231). 378 NYSE preferreds get no vendor facts because Massive spells them differently from Alpaca (`ABR.PRD`); a symbol map would close it. | Reading any row on the Scanner screen as more than a move. |
| `F-44` | **The trade-idea committee has never passed an idea: 0 of 120 since 2026-10-04.** All 118 completed runs (70 from the morning scan, 50 ad hoc, 17 of those SOXL) ended at the research manager with `no_trade`. None reached the trader, the risk manager or core-api's gate; the other 2 failed before the committee. The answers parse correctly, so this is the model's decision, not a parse failure. Two choices compound. idea-scout hands it the session's biggest movers (median one-day move 22.8%, 33 of 69 under $5, no direction hint), which are largely what the manager's prompt lists as reasons to decline: extended (51 theses), poor reward to risk at the current price (50), illiquid (33), not shortable (32), corporate-action repricings such as CTVA's spin-off or SLN's merger offer (16). The prompt also says "Most candidates should be 'no_trade'". So the stages built to filter have never run on a real idea. Census: `docs/verification/2026-10-20-idea-committee-census.md`. **Not fixed.** The operator chose both (2026-10-20). First, recalibrate the manager: no default to no trade, plan an entry zone instead of chasing the last print, and let the risk manager and the gate filter. A dry-run replay of the stored runs judges it before the live prompt changes (PLAN F-44). Then change what the scout ranks: swing setups rather than top movers; leave out corporate-action repricings, non-shortable names as shorts, and sub-$5 frenzies. **Replay, 2026-10-21** (`docs/verification/2026-10-21-f44-replay.md`): under the candidate manager, 50 of the 125 stored runs end in an approved idea that passes the gate, against 0 live. **Live 2026-10-22** (operator's call): the candidate manager, with the manager's and risk manager's token limits raised and the committee's case file prompt-cached (PLAN F-44). **First live approvals 2026-10-22:** 3 of the operator's 4 analyses approved and passed the gate (NVDA, SOXL, MU, all short; `docs/verification/2026-10-22-f44-live-caching.md`). The manager half is done; the scout half stays open in PLAN F-44. | Every trade idea, on the Ideas screen and from "Analyze". |
| `F-45` | **The scout's news check pages one request per article, all in one pacer slot.** `Alpaca::news` sends `start = since`, `limit` and `sort = desc` and no `end` (`crates/context-sources/src/alpaca.rs:277-281`). The SDK's `NewsClient::news` is `get_paginated` (alpaca-rs-client 0.4.2, `src/data/news.rs:34-38`). Its page size `PAGE_LIMIT_NEWS` = 50 (`src/rest.rs:116`) applies only when the query carries no `limit` (`apply_default_limit`, `src/rest.rs:120-127`), so the page is the caller's `limit`, and `paginate` follows every non-empty `next_page_token` (`src/rest.rs:142-156`). The scan walks of both funnels ask with `limit` = `IDEA_NEWS_MIN_ARTICLES` = 1 over the last `IDEA_NEWS_DAYS_BACK` = 7 days (`services/idea-scout/src/scan.rs:248-253`, `services/idea-scout/src/swing/mod.rs:370-375`): one HTTP request per article published from `since` to now, of which the adapter keeps the first (`.take(limit)`, `alpaca.rs:287`). The context gather asks for 8 (`IDEA_NEWS_LIMIT`), so one request per 8 articles (`services/idea-scout/src/context.rs:69-75`). Every page runs inside the call's one `self.pacer.slot()` (`alpaca.rs:277`), so none is paced client-side. A 429 is retried up to 3 attempts per request (`send_raw`, `src/rest.rs:262-264`, `:324-363`); then the call errors and the check fails open (`filters::news_available(None, _)`, `services/idea-scout/src/filters.rs:91-96`). Evidence that one page does not hold the window: the limit-8 capture `crates/context-sources/tests/fixtures/alpaca/news_nvda.json` (`PROVENANCE.md:24`) carries a non-null `next_page_token`. The live request count per scan has not been measured. **Fix (not made):** a page of 50 (the vendor's maximum) and `end = now`, as slice 3's `news_until` sends (`alpaca.rs:296-327`): the newest `limit` in the window is the same answer, from one request per 50 articles. Deferred by plan: F-44 D slice 3 added `news_until` for its dry run and left the live read as it was. | Every symbol a morning scan's walk reaches (both funnels), and every idea's context gather; the most for names with the most news. |
| `F-46` | **The movers funnel posted a spin-off's ex-date as a +52% move.** idea-scout's movers scan computes each name's change from the previous session's grouped close (`services/idea-scout/src/universe.rs`, `change_pct`), as fetched at 08:30 New York, and checks no corporate action. The live post of session 2026-10-14 recorded SKYD at `change_pct` 52.31931 at a close of 7.06, so a previous close of 4.635. The F-44 D dry run, reading the same bars later, has that previous close at 9.27, exactly twice, and the move at −23.84% (`docs/verification/2026-10-24-f44d-scan-dryrun.md`, G0). Alpaca lists no SKYD split, only a spin-off ex 10-14 (warrants, `SKYD.WS`). Why the 08:30 read had half the previous close is not known, and F-41's split adjustment would not have caught it. The swing funnel drops such a name (`move_too_extended`; `corporate_action` once the spin-off is processed). **Not fixed:** find the cause first (the grouped bar for 10-13 as served on 10-15), or let it go with the movers funnel when `IDEA_SCAN_FUNNEL=swing` goes live. | A movers-scan candidate whose move is a data artifact, posted to the committee. |
| `F-47` | **FIXED and verified on paper (2026-10-26, `docs/verification/2026-10-26-f47-calendar-fix.md`: 4,212 rows where the same window answered 1,500; nothing lost to the halves).** **The earnings calendar was read in one request, and Finnhub caps one at 1,500 rows, latest dates first.** ETF look-through S1 (paper-run run 40211726793, 2026-10-25, `docs/verification/2026-10-25-etf-calendar-probe.md`) asked for 10-26 to 11-24 whole and in halves: all three answered exactly 1,500 rows, and the whole lost 1,497 early-November (symbol, date) pairs the halves list. The scout's own 14-day lookahead is capped too in earnings season: from 10-26 the context's window is that run's first half. A stock whose report fell in the lost early dates had no next earnings, so the scan's blackout passed it (`filters::earnings_blackout(None)`) and the gate flagged `EarningsUnknown` instead of `EarningsWithinHorizon`. **Fix:** `crates/context-sources/src/finnhub.rs` splits any window that answers `CALENDAR_ROW_CAP` rows or more until every window is under it; a single day still at the cap is an error (the scan's `earnings_calendar_unavailable`). Unit tests use a fake calendar that cuts like the vendor; removing the split fails four of five. **Seen live:** the F-44 D gate's first scan (2026-10-26 08:30 ET) ran before the fix deployed. AMT, reporting 10-27, passed the blackout, and HWM, reporting 10-29, read "earnings unknown". | In earnings season, a scan candidate reporting within days passed the blackout, and its idea read "earnings unknown". |
| `F-48` | **The backtester exits on a stop or target only when a bar closes through it; the broker's legs fire inside the bar.** Found 2026-11-29, reviewing the SOXL desk design against the code. `spec_engine::exit::evaluate_exit` compares `bar.close` with each level, and `tools/backtester/src/engine.rs` resolves only the intents the interpreter queued (`fills::resolve_exit`, on the next bar); nothing simulates a bracket's resting stop and target. Live, an attached bracket's stop sells on the first trade through it and its target fills on a touch, whatever the bar's close. So a bar whose low pierces the stop and closes above it is a stop-out live and a held position in the backtest, and a target touched inside a bar is taken live and missed in the backtest. The promotion gate judges every `signal_based` spec on these exits, and the error runs both ways and grows with the spec's bar width (a `1d` spec sees one close a day). The fill model is as designed on 2026-07-17 (`docs/superpowers/specs/2026-07-17-backtester-design.md`, "Fill model"); what it missed is that the live stop is the broker's, not the interpreter's. Fix: PLAN D19 (simulate the resting legs against each bar's low and high, stop first when one bar holds both, from the two prices fixed at entry; DECISIONS 38). Not fixed in the branch that found it: it changes every existing spec's backtest, so the gate's goldens have to be re-run and the difference recorded. | Any bar after an entry whose range crosses a broker-held level that its close does not. |
| `F-49` | **A strategy's kill switches compare whole-account equity with the broker's prior-close equity, so a cash transfer or another strategy can trip or hide them.** Found 2026-11-29 (the same review), by reading the code, not from an incident. bot-runtime builds `EvalCtx` from `GET /account/equity` (`equity`, and `last_equity` as `day_start_equity`; `services/bot-runtime/src/driver.rs`), and core-api passes the broker's two figures through (`submit/http.rs`, `account_equity`). `spec_engine::risk::check_kill_switches` halts when equity is `daily_loss_kill_pct` under `last_equity`, or `max_drawdown_kill_pct` under the peak. A same-day withdrawal therefore reads as a loss to every running strategy, a deposit hides one, and one strategy's loss counts against every other's limit. A tripped kill halts that version until a new one is activated (`driver.rs`: "not trading until a new version is active"), so a false trip costs a re-promotion. The figures are account-level by design (principle 9); the defect is that a cash movement is not P&L. It matters most on a live account, where transfers happen. Fix for the SOXL desk: PLAN D18 (limits on the instrument's own P&L from the fills ledger, a daily stop that resets, DECISIONS 37). For every other strategy: net the day's cash activity out of the daily comparison, or measure the strategy's own P&L. | A deposit or withdrawal on a day a strategy runs; two strategies running at once. |
| `F-50` | **The paid Massive plan lapsed, and the nightly universe-facts job failed every night from 2026-12-03 (Massive 429: "exceeded the maximum requests per minute").** `facts:universe` expired, so scanner rows lost cap, sector and ADV20 and the swing funnel its cap and volume filters. Audit and per-call plan: `docs/runbooks/massive-free-plan.md`. **universe-facts fixed in code (option B, operator 2026-12-08):** it reads Nasdaq Trader's symbol directory, SEC EDGAR and Alpaca's daily bars, and no Massive (DECISIONS 46, `docs/runbooks/universe-facts.md`); needs the operator's `SEC_USER_AGENT` secret (#368). **Still on Massive:** idea-scout's 08:30 grouped-bar reads and report news (rows 4–5 of the runbook), at risk of 429 on a Monday. | universe-facts: its first good run on the paper host (PLAN, F-50 option B). idea-scout: the first 429 in a morning scan. |
| `F-52` | **Two strategies on one symbol, or a strategy and a hand-bought position in its symbol, share one position.** Found 2026-12-22 (F-51), by reading the code. The interpreter takes any position in its symbol as its own: it does not enter beside it, starts applying the spec's own exits to it on the next bar, and an exit closes the whole broker position (`interpreter.rs` reconciliation; `POST /positions/{id}/close`). So `soxl-us-c48c` and `soxl-us-fa0a` active together can close each other's trades, and either can sell SOXL bought by hand. Fix: refuse a second active strategy on a symbol at activation, or attribute quantity per strategy from the fills ledger and close only that. | Two strategies active on one symbol, or a hand-bought position in an active strategy's symbol. |

**2026-10-16: the plan, and a backtest defect it found.**
- **Authorization.** A bot's out-of-hours order is routed only while an active `sessions: extended` spec covers the
  symbol. By the operator's choice, `soxl-us-c48c` v2 is v1 with only `schedule.sessions: extended` changed
  (paper-run `f3-register`, run 38831898370). core-api's gate approved it.
- **The run.** Paper-run `f3` drives the three items as the service principal, in the after-hours session. It
  sends a 1-share SOXL entry and the bot's close, and watches the expiry, reclaim and re-arm if anything misses.
  A bot's extended price is always at or through the touch, so a miss cannot be forced; the record says whether
  that branch ran.
- **The defect.** v2's gate run showed 13 trades with 0 stop and 0 take-profit exits, against 23 of 40 for v1.
  - Cause: `defers_to_the_regular_session` asked whether a bar's OPEN was in regular hours. A daily bucket
    opens at 00:00 UTC, so every daily bar of an extended spec deferred its broker-held legs, though it holds
    that day's regular session, where the live stop fires. An hour bar opening at 09:00 ET was wrong the same
    way.
  - Fix: `FillConfig.bar_width_ns`, set from the spec's timeframe by `run_backtest`. A leg defers only when no
    part of the bar is regular session (`common::session::us_regular_secs_between`).
  - Unchanged on purpose: a fill at the open (an entry or a runtime exit) still pays the extended figure at that
    instant, which is where the live order goes out too.
  - Tests: a daily bar holding the session fills its stop; a Saturday bucket still defers; the 09:00 ET hour
    fills and the 08:00 ET hour defers; a daily bar still pays the extended figure at its open. Reverting the
    predicate fails two of them.
  - **Re-judged on the fix** (paper-run `f3-register`, run 38834249264, core-api `122035f`): promotion 6,
    Pass. 45 trades, exits signal 26 / stop 12 / take-profit 5 / time 2; Sharpe 0.875, return 6.71%, max
    drawdown 2.87%. The defective model's run (promotion 5) had 13 trades and no stop or take-profit exit.
    v2's figures are not v1's (40 trades, Sharpe 0.205): an extended spec's daily bar folds the pre-market
    and after-hours prints too, so its RSI reads different closes.
  - **v2 activated by the operator 2026-10-16 02:44:48Z.** core-api's activation WARN told them its
    entries "stay in the regular session" (`driver::may_open_position`). That function is long gone,
    and out of hours a bot entry goes as an extended-hours limit with its stop placed after the fill.
    The warning and its comment now say so.
- **The run, 2026-10-16 16:30 ET** (paper-run `f3`, run 38962705047, core-api `9905225`). It was
  SOXL-scoped by the operator's choice, so the AAPL bot's 34 shares were neither a blocker nor touched.
  - Entry: a market buy of 1 SOXL with `protective_stop_px` 86.71 got 202. It went out as limit 94.42
    (ask 94.28 + 15 bps), `extended_hours`, TIF day, and filled.
  - The PostFill stop (GTC, 86.71) was placed about a second later, and Alpaca accepted it out of hours.
  - Exit: the bot's close got 202. It cancelled the reserving stop and re-armed the position for the
    sweep, and the sweep held off while the close owned SOXL ("instrument busy").
  - The exit went out as limit 94.12, `extended_hours`, and filled in 0.23 s at 94.27.
  - SOXL was left flat. Items 2 and 3 did not run because neither order missed.

<details><summary>The row's text before 2026-10-16</summary>

> | `F-3` | *(authoring, judging, manual trading AND bot exits have all shipped)* **Correction 2026-08-21: this row used to say an extended spec "cannot be activated". That is false and had been for some time** — `activate` permits it, WARN-logs it, and grants out-of-hours EXIT flow. What is actually open: an extended exit cancels its own bracket and then rests as a limit that may not fill, so the position can sit unprotected for the rest of the session and into the regular open; the backtester cannot model a limit that misses; and none of it has run live. Full analysis and slices: `docs/superpowers/specs/2026-08-21-extended-hours-execution-spec.md`. **Correction 2026-08-21 (second): this row also said "ENTRIES stay refused (`driver::may_open_position`)". Also false** — entries ship, guarded by the PostFill shape rather than a bracket, and `may_open_position` no longer exists. The 09:30 boundary was listed here as unhandled and is now bounded by `submit::extended_expiry`. | Activate an `extended` spec and let it trade out of hours. |

</details>

**Partly verified live 2026-09-08** —
`docs/verification/2026-09-08-f3-extended-session.md`. In a real 16:00–20:00 ET
session on paper, an operator extended entry filled and the exit routed as an
extended limit, and the expiry sweep was shown FINDING a stale operator order
and declining it (`ExpiryStats { expired: 1, ours: 0, canceled: 0 }` at 301s
against a 300s bound). The row above is otherwise unchanged: what stays open is
the BOT half — the sweep cancelling a bot's stale extended order by id, the
re-arm after a missed exit, and R2's 09:30 boundary, which an after-hours
session structurally cannot test because an extended `day` order placed at
16:13 expires at 20:00 the same evening. That one needs a pre-market run.

**R2 proven, and the bot half's blocker retired — 2026-09-16 / 2026-09-30.**
The pre-market run happened (`docs/verification/2026-09-16-f3-premarket-bot-half.md`):
**R2 is proven** — an extended `day` limit placed at 04:05 ET was still `new`
at 09:29:59 and 09:30:30, `extended_hours` true, due to expire at 20:00, so
Alpaca does not end it at the regular open. The sweep found it on 319 passes
and correctly declined it every time (`expired: 1, ours: 0`), because an
operator owned it.

**The bot half did not run, and the reason was the tape, not the odds.**
feed-handlers defaulted to IEX, which keeps 08:00–17:00 ET hours: 0 SOXL bars
04:00–08:00 on every live day from 2026-08-18. That record concluded "needs
SIP, not more mornings", and read `.env`'s note as meaning SIP waited on an
Algo Trader Plus upgrade.

**That note was stale.** Re-measured 2026-09-30 against this same paper
account: AAPL 1m bars 04:00–08:00 ET on 2026-09-29 return **0 on `iex` and 187
on `sip`**, and both the `v2/iex` and `v2/sip` websockets authenticate. The
scanner has been reading SIP since 2026-08-18, which is the entitlement that
was already being relied on. So the blocker is a one-knob config change, now
made: `ALPACA_DATA_FEED=sip` in the `local` overlay, which re-points the
stream and the REST backfill together.

It also closes a gap wider than `F-3`. `tools/backfill` writes real SIP
minutes into the same `md_bars_1m` the 1095-day promotion backtest reads, so
until now an extended spec was **judged on a pre-market tape the live bot
could never receive**. Provenance stays honest either way since `#89`
(`Source::AlpacaIex` vs `Source::AlpacaSip`).

**Second run DONE 2026-10-01 — the feed blocker is confirmed dead; the bot
simply did not signal.** `docs/verification/2026-10-01-f3-premarket-sip-run.md`:
**326 SOXL pre-market bars 04:00–09:29** against the previous run's 21, near
complete minute coverage (56–60 of 60 every hour), **537 bars reaching the bot**
and **32 fresh 15m buckets evaluated** (`bot_timeframe_bars_total` 8 → 40). It
placed no order. The three items below stay open, but the reason has changed
from "starved of bars" to "the strategy declined" — which is the low-odds case
the original note predicted, wrong while the feed was broken and correct now.
Next capture armed for 03:50 ET 2026-10-02.

**What is still genuinely open on `F-3`** — three items, all needing one
pre-market session with the bot fed: a bot entry routed as a marketable
extended limit with its PostFill stop placed; the sweep cancelling a stale
**bot** order by id (`ours > 0`); and re-arm after a missed exit.

**`F-3` — the manual half is DONE (2026-08-16); the bot half stays deferred.**

**Operator decision, 2026-08-16:** equities may trade pre-market and
after-hours, **but only when the operator asks for it, per order**. Shipped:
`OrderRequest.extended_hours` (default false, so every existing order is
byte-identical on the wire), the broker's own rules enforced in
`risk::validate` as an `extended_hours_unsupported` violation — limit orders
only, `time_in_force` of day or gtc only, never crypto — and the flag emitted
to Alpaca for equities. The order ticket carries a checkbox that is off on
every new ticket and never remembered.

**Bots cannot set it, and are told so.** The check lives in `submit::http` on
the authenticated principal, NOT in the risk engine: the engine deliberately
judges the order and not the caller, and `strategy_id` is wire-settable
metadata a bot could simply omit. A service token asking for extended hours
gets a 403 that names the reason; it is never silently unset, because a caller
that believes it queued an extended-hours order and did not finds out from a
missed fill. With no principal at all (`AUTH_ENABLED=false`) it fails closed —
no principal, no operator, and "the operator asked" is the premise.

Verified live 2026-08-16 (paper): a service token was refused 403 while an
ordinary bot order still returned 202, and Alpaca accepted the exact body the
mapper builds (`extended_hours: true`, limit, day) and echoed
`extended_hours=True`. Both test orders were cancelled; account left flat.

**The judging half shipped too (2026-08-16).** A spec can now say which
sessions it trades and be honestly judged on them:

- `schedule.sessions: regular | extended`, optional and defaulting to
  `regular`, so every spec written before it keeps its exact meaning. Read in
  exactly one place — `AnySpec::equity_sessions()` — because four call sites
  decide which bars a spec acts on (the gate, the factory's pre-gate backtest,
  `bot-runtime`'s live loop, the backtester CLI) and they must agree.
- `common::session::Session::UsExtendedHours` (04:00–20:00 ET) beside the
  regular predicate, sharing one weekday/DST window helper. Alpaca's overnight
  session (20:00–04:00) is deliberately excluded: it spans two calendar days,
  which this predicate cannot express without becoming a different shape.
- **Per-session friction.** `FillConfig::for_bar` charges
  `PROMOTION_BACKTEST_EXTENDED_SLIPPAGE_BPS` (default 25) on pre-market and
  after-hours bars and the ordinary figure during regular hours — and ONLY for
  a spec that asked for extended sessions, so crypto and regular specs are
  untouched. One knob for both sessions was the original objection here.
- **A volume gate.** A bar in which nothing traded fills nothing. It does not
  model book depth or a queue; it refuses to invent a counterparty where the
  tape shows none, which is the one piece of fill realism the available data
  actually supports. The hand-verified golden report passes unchanged, so this
  costs bars that really traded nothing.

Measured on a year of real backfilled `MSFT.US` bars, same spec both ways:
regular gave 126 trades at Sharpe -5.55, extended gave 103 at -9.10. Varying
the extended figure alone (5 / 25 / 100 bps) moved it to 137 / 103 / 52 trades,
which is the friction demonstrably landing on extended bars and nowhere else.

**The "still deferred" block below is OBSOLETE — corrected 2026-10-01.**
Every item in it has since shipped, and four of its claims were flatly
contradicted by the corrected row at the top of this entry, ~110 lines above:

| Claim below | Reality |
|---|---|
| "A strategy cannot RUN in those sessions, and activation refuses one by name (409)" | `activate` **permits** it. `strategy_registry/http.rs:553` comments "An extended-sessions spec IS activatable now" and WARN-logs instead. There is no 409 path |
| "Entries wait on an operator decision about #6" | Entries ship, guarded by the PostFill shape rather than a bracket |
| "`OrderRequest` has no field for it" | `risk/request.rs:66` `pub extended_hours: bool`, across 29 files |
| "`schedule` has no session field" | `contracts/src/spec.rs:230` `equity_sessions()`; `schedule.sessions: regular \| extended` |
| "`UsRegularHours` is applied to every equity spec" | The spec selects: `bot-runtime/src/driver.rs` matches on `inputs.sessions` |
| "Per-session slippage and fees… is one number" | `PROMOTION_BACKTEST_EXTENDED_SLIPPAGE_BPS` (default 25), described as shipped earlier in this very entry |
| "Fill realism… assumes a fill wherever a bar exists" | The volume gate shipped — also described earlier in this entry |

What is *actually* left on `F-3` is the three bot items named in the row at the
top. Kept below rather than deleted, per this file's header rule.

<details><summary>Original "still deferred — the execution half" analysis (2026-08-16, obsolete)</summary>

`docs/superpowers/specs/2026-08-16-extended-hours-execution-design.md`. Its
central finding, read from Alpaca's docs: bracket/OCO, stop and stop_limit are
all refused with `extended_hours`, and a stop resting from the regular session
does not trigger on extended-hours prints — so a position OPENED in an extended
session cannot be broker-guarded at all, which collides head-on with principle
#6. The recommendation is therefore exits-first: an extended strategy may only
reduce or flatten a position opened during regular hours, which cannot create
an unguarded position and whose unfilled-order failure mode is benign. Entries
wait on an operator decision about #6. A strategy cannot RUN in those
sessions, and activation refuses one by name (409, message says why). The
blocker is not the backtest: `bot-runtime` places **market** orders
(`sink.rs`), and Alpaca rejects `extended_hours` on anything but a limit. That
means limit orders from bots, which means an order that does not fill — no fill
event, so no broker-held protection (principle #6), a resting order carried
into the next session, and the next bar deciding while the previous order is
still open. That is an execution model this platform has never had and it needs
its own design. What remains beyond it:

- **Per-session slippage and fees.** `PROMOTION_BACKTEST_SLIPPAGE_BPS` is one
  number. Pre-market spreads are multiples of regular-session ones, so a single
  figure is wrong for one session or the other.
- **Fill realism.** Extended-hours books are thin; a backtest that assumes a
  fill wherever a bar exists is least defensible exactly there.
- **Order plumbing.** Alpaca requires explicit extended-hours flags on equity
  orders, and `OrderRequest` has no field for it. `time_in_force` interacts
  (DAY vs the extended session).
- **Spec surface.** A strategy would need to *say* which sessions it trades;
  `schedule` has no session field, so today the answer is implicit.

Until then, `common::session::Session::UsRegularHours` is applied to every
equity spec in both the backtest and the live loop, and the two share one
predicate so they cannot drift apart.

</details>

**`F-4` is FIXED (2026-08-16) — one field, one encoding.** `Violation` already
derived `Serialize`; the two `format!("{v:?}")` sites (`gate.rs`'s geometry
fold and `backtest_gate::judge`) were throwing that away. `judge` and
`BacktestOutcome::Ran` now carry `Vec<Violation>`, and the handler serialises
them, so core-api's own entries land in exactly the externally-tagged shape the
submitter's arrive in.

The third shape is gone too. A non-run outcome — no bars, or the run itself
failed — was pushed in as a bare code string; `BacktestOutcome::as_violation_value`
now renders it as `{"InsufficientBars": {"found": 0, "required": 500}}` or
`{"BacktestUnavailable": {"code": "backtest_unavailable"}}`. The `Unavailable`
message is deliberately NOT included: it carries whatever the bar fetch or the
backtester said, and a stored report is not the place for internal error text.

Proven live on k3d against the rebuilt core-api, by submitting a promotion that
*claimed* `Pass` (the only path that makes core-api run its own gates). It came
back `rejected`, and the stored row reads:

    elem_type | violation
    object    | {"TooFewTrades": {"min": 10, "enforce": true, "recomputed": 0}}

`jsonb_object_keys` over `report->'violations'` — the query that used to fail
with "cannot call jsonb_object_keys on a scalar" — now runs. The synthetic
promotion row was deleted afterwards; it carried a fabricated `claimed_backtest`
and had no business staying in the registry's history.

**Fix-forward, no history rewrite.** Rows written before this keep the string
form — reconstructing structure from Debug text is guesswork, and promotion
records are evidence. `where jsonb_typeof(v) = 'string'` finds the old ones.

~~**`F-4` — one field, two encodings.**~~ Found 2026-08-16 reading real promotion
reports (`docs/verification/2026-08-16-factory-reask-live.md`). Agent-side
violations serialise as JSON objects:

    {"SharpeBelowMin": {"min": "0", "enforce": true, "recomputed": "-0.0288"}}

while the authoritative ones core-api produces when it re-runs the backtest
arrive as Debug text:

    "SharpeBelowMin { recomputed: -3.7186…, min: 0, enforce: true }"

Both go into the same `report->'violations'` array, so the shape depends on
whether the submission claimed a Pass. Every reader has to branch on
`jsonb_typeof`, and the obvious query (`jsonb_object_keys`) fails with "cannot
call jsonb_object_keys on a scalar" against the string form. Not urgent — no
consumer parses this yet beyond the UI's summary — but it will be a trap for
the first one that does, and the numbers inside the string are the *only* place
the authoritative reasons are recorded.

**`F-5` is FIXED (2026-08-16) — readiness now needs a confirmed skew.**
`ClockMonitor` counts *consecutive* over-threshold samples and only reports
`Skewed` at `CLOCK_SKEW_CONSECUTIVE` (default 3); one good sample resets the
streak to zero rather than decaying it, because a clock that reads correctly is
correct now — the earlier readings were the measurement being wrong, not the
clock. Staleness still outranks the streak, so "samples stopped landing" cannot
hide behind a clean run. `/healthz` and `/readyz` gained `skewed_streak` and
`skew_streak_required` (additive), so a building skew is visible before the pod
leaves its Service, and the log splits: an unconfirmed sample is `info`, the
one that actually pulls the service out of rotation is `warn`.

Cost: at most `3 × CLOCK_SAMPLE_SECS` of detection latency on a real skew,
which is acceptable precisely because a real skew does not heal itself between
samples.

Proven live on k3d the same day, by forcing every sample over the line with
`CLOCK_DRIFT_MAX_MS=1 CLOCK_SAMPLE_SECS=10` on core-api:

    streak=1  INFO  ...waiting for confirmation before going unready   pod 1/1
    streak=2  INFO  ...waiting for confirmation before going unready   pod 1/1
    streak=3  WARN  ...on consecutive samples; the service is now unready
              /readyz 503 {"state":"skewed","skewed_streak":3,...}     pod 0/1

Both halves matter: the single sample no longer takes the service out, and a
persistent skew still does. Reverting the override returned it to `1/1`. Six
unit tests in `crates/common/src/clock.rs` cover the streak, the reset, the
`=1` (old) behaviour, and staleness outranking a clean streak.

~~**`F-5` — a bad NTP sample is a service outage.**~~ Found 2026-08-16, live, when
it broke a factory cycle mid-verification: core-api sat `0/1` with `/healthz`
200 and `/readyz` 503 `{"status":"clock_skew","offset_ms":957}`, while
`timedatectl` on the host reported the clock synchronised. `ClockMonitor`
(`crates/common/src/clock.rs`) samples `pool.ntp.org` every 60s and readiness
is gated on the last value, so a single bogus sample drops the pod out of its
Service and every dependent call fails at the connection: the factory's
registry submit here, but the same door closes on the order path and the UI.

Gating readiness on clock sanity is right — a wrong clock corrupts bar
alignment and idempotency keys, and that reasoning is written into the module.
The defect is trusting a single unvalidated sample from a public pool over a
laptop's network. Worth considering: require N consecutive skewed samples
before going unready, keep a median of the last few, and treat a sample that
disagrees wildly with the previous one as a failed sample rather than a new
truth. Note also that a *failed* sample leaves the last value in place, so a
bad reading persists for the full 300s staleness window if sampling then stops
working — and `Stale` is also not ready.

This is NOT the known-benign `ntp sample failed` log spam; that spam is noise,
this sample value is load-bearing.

**`F-6` is FIXED (2026-08-16) — Tilt owns the prompts now.**
`scripts/sync-agent-configmaps.sh` is the single definition of how those two
ConfigMaps get into a cluster. `bootstrap.sh` calls it as a first-boot seed,
and a Tilt `local_resource` named `agent-config` calls it with
`deps=['services/agent-runner/prompts', 'services/agent-runner/factory_schedule.yaml']`,
so editing a prompt re-applies it exactly as editing code rebuilds an image.
`agent-runner` gets `resource_deps=['agent-config']`, because started without
its prompts `PromptStore` finds an empty mount (the volume is `optional: true`)
and every stage fails with `MissingPrompt`.

The script also does the thing the old comment left to the reader: prompts
hot-reload, but `factory_schedule.yaml` is parsed once at startup, so it
compares the live ConfigMap against the file and restarts `agent-runner` **only
when the schedule actually changed**. And it prints the architect.md hash on
every run, since that comparison is what would have caught this in the first
place.

Kustomize still cannot own these — a `configMapGenerator` may not reference
paths outside its own root, and the files must stay under `services/agent-runner/`.
What changed is that the imperative path is no longer *manual*.

Proven live on k3d: `agent-config` ran inside a full `tilt ci` (exit 0, all
nine services rebuilt) and applied both maps before agent-runner started; a
drifted schedule triggered exactly one restart (`restartedAt` 18:00:27 →
18:39:00) and an unchanged re-run triggered none.

~~**`F-6` — deploying does not deploy the prompts.**~~ Found 2026-08-16: the
cluster was running `architect.md` from one commit back, and had never received
`8697d00` at all. `agent-prompts` and `factory-schedule` are created
imperatively by `deploy/k3d/bootstrap.sh`, so they are outside the kustomize
tree, outside Tilt, and unaffected by any rollout. Prompt commits reach the
cluster only when someone re-runs that part of bootstrap.sh by hand — which
means "I committed the prompt fix and the pods rolled" is not evidence the
model saw it. Same family as the `trading-secrets` note in that script, and it
deserves the same fix: either fold the prompts into the kustomize tree with a
content hash, or have Tilt re-apply them on change.

**`F-1` is FIXED (2026-08-13, `tools/backfill`).** The diagnosis below was
right about the symptom and wrong about the remedy: it said the fix was
"history: leave the feed running, or backfill", treating those as comparable.
They are not. Alpaca serves **a year** of 1m crypto bars for both instruments
(verified back to 2025-08-13), so this was never days of waiting — it was a
batch job nobody had written.

`tools/backfill` loaded **856,018 bars** for BTC-USD.X and ETH-USD.X in ~75
seconds. The very next factory cycle produced **the first `Pass` in the
platform's history**: `btc-1h-zscore-mean-reversion-tight` v1, 7 trades, Sharpe
5.28, max drawdown 0.10%, **zero violations** — and core-api's independent
recompute agreed with the submitter's claimed numbers to five decimal places on
Sharpe and exactly on trades, drawdown and return. Cycle stats went from 17
consecutive `pass: 0, fail: 2` to `pass: 1, fail: 1`.

The remaining failure is now a real one. `eth-trend-breakout-conservative` still
records `TooFewTrades` — with 364,255 bars available, which means the breakout
simply never triggered. That is a strategy verdict, not a plumbing verdict, and
it is the first time this factory has produced one.

Two things worth keeping:

- **Approval is not activation.** A `Pass` writes an approved registry version
  and nothing else: `strategy_active_versions` stayed at 0 and `bot-runtime`
  kept idling. Arming the factory still cannot place an order.
- **The pre-existing crypto bars were already `source = 2`** (Alpaca's own
  crypto feed), not Coinbase/Kraken, so `ON CONFLICT DO NOTHING` left every
  live-recorded minute untouched — 492,777 BTC rows total against 492,098
  inserted. The source filter added to `fetch_bars` still matters for the
  general case (equities are `ALPACA_SIP = 1`), but crypto never actually had
  two writers.

The original entry follows, because the reasoning about *why not to lower the
thresholds* is still binding.

**`F-1` as originally filed — the gate is right and the data is thin.** As of
2026-08-13 the whole of `md_bars_1m` was:

| instrument | 1m bars | span |
|---|---|---|
| SOXL.US | 860 | 1d 08:48 |
| AAPL.US | 813 | 1d 08:50 |
| SPY.US | 792 | 1d 08:05 |
| BTC-USD.X | 674 | 1d 19:03 |
| ETH-USD.X | 333 | 1d 19:02 |

`backtest_gate` rolls 1m bars up to the spec's timeframe
(`spec_engine::timeframe::roll_up`), so a `schedule.timeframe: 1h` spec sees at
most ~43 bars here — and fewer, since the coverage is sparse within that span.
A `zscore_reversion` with `lookback_bars: 120`, or an `sma_cross` with
`slow: 200`, can never warm up, so no signal fires, so `num_trades` is 0 and
`min_trades: 1` fails the spec. ETH-USD.X is worse: 333 bars is below
`VerifyConfig::min_bars` (500), so it does not get a backtest at all.

**Do not fix this by lowering `min_trades` or `min_bars`.** Failing closed on
absent data is the deliberate design of `backtest_gate` — its module docs say
so, and the alternative it names is exactly the silent-verification hole the
module exists to close. This part remains binding after the fix: the answer was
to supply the data, and the thresholds were never the problem. Lowering them
instead would have started passing strategies on a handful of candles.

Worth knowing before deciding: with `FACTORY_SCHEDULE_ENABLED=true` and
`FACTORY_SCHEDULE_INTERVAL_SECS=3600`, each tick runs both briefs through the
six-agent pipeline against a live frontier model. From arming on 2026-08-12 to
2026-08-13 23:19 that is 17 consecutive cycles, every one `pass: 0, fail: 2`,
and the verdict was predetermined by the data rather than by the strategies.
That spend is no longer wasted — since the backfill, a tick can pass — but the
scheduler is still an hourly frontier-model bill running unattended, and that
is worth deciding deliberately rather than by default. It authors only:
promotion writes an approved registry version and activation stays a separate
admin step, so no tick can place an order.

**`O-3a` is FIXED (2026-08-12, branch `o-3a-deferred-boot`).** `/healthz` is now
served *before* the dependency connect: `common::server::run_service_deferred`
builds the health router, binds the listener, and only then spawns the caller's
`boot`, which mounts the real router into a `common::deferred::BootGate`
whenever the dependency turns up. The retry budget is gone entirely —
`connect_until_ready` has no deadline, because nothing is waiting to kill it.
`/readyz` reports `waiting_for_dependency` until the mount, so an unready pod
leaves the Service instead of answering 404 for routes it has not built.

Verified live on k3d, both services, record in
`docs/verification/2026-08-12-o-3a-deferred-boot.md`:

- **core-api waited 301 seconds** on a Postgres that was refusing
  authentication, in one container, `restarts=0`, then logged
  `dependency reachable after retrying elapsed_secs=301` → `routes mounted` →
  OMS loop + reconcile sweep, and went `1/1`. That is 20× the old 15s budget
  and 9× the ~33s window that produced exit 137.
- **The gateway waited 375 seconds** with `redis` scaled to zero, logged the
  five-minute reminder at `waiting_secs=315`, and mounted `/ws` in place when
  redis came back.
- An order was placed and closed through the router that mounted late — paper
  BTC-USD.X, filled and flat, broker-confirmed.
- `strategy-controller`, which still connects in `main`, hit the identical
  Postgres fault at the identical moment and sat in `CrashLoopBackOff`. Same
  fault, two code paths, side by side.

Three things an operator will notice. An unready pod leaves the Service, so
Traefik answers **503, not 404** — `/ws` returned
`{"service":"gateway","status":"waiting_for_dependency"}` while unmounted. A
rollout now **blocks honestly** while a dependency is down, with the old
ReplicaSet still serving (`tilt ci` inherits this). And a malformed `REDIS_URL`
now **exits non-zero** instead of serving health-only forever, as do a broken
`instruments.yaml` and an unparseable submit config — those are hoisted above
the bind on purpose.

One nuance recorded rather than fixed: a wrong password retries *forever*.
`connect_until_ready` does not inspect the error, so bad credentials are
indistinguishable from a dependency that has not arrived. The service stays up,
unready, and says why every 30 seconds — louder than the silent degrade it
replaced, quieter than a crashloop. Change the `Err` path in `boot` if that ever
looks wrong, not the retry loop.

**`O-3` is FIXED (2026-08-12, `3e60efc` + `834bdfa`).** core-api and the gateway
now retry a failed dependency connect on a shared backoff (attempts at
0/1/3/7/15s) instead of degrading on the first failure, and a service that does
end up degraded sets a `service_degraded` gauge and repeats the reason every
five minutes rather than saying it once at boot.

Verified live rather than by unit test: `redis` scaled to zero, the gateway
restarted into a world without it, `redis` scaled back mid-retry. The **same
container** logged `dependency reachable after retrying` at `elapsed_secs=15`
followed by `gateway ws ENABLED`, with `restarts=0`.

Two things that only running it revealed, both now covered by tests:

- The first budget (120s) got the gateway **SIGKILLed** — nothing serves
  `/healthz` during the retry, so the liveness probe killed it at ~33s and the
  loop never reached its own degraded path. That is *worse* than the instant
  degrade it replaced. The budget is bounded by the probe arithmetic now, pinned
  by `budget_fits_inside_the_liveness_probe_window`.
- The loop then quit at **7s of its 15s**, because it bailed whenever the next
  backoff would overshoot. The delay is clamped to the remaining budget instead.

Scope was deliberately narrow. Only the *connect* retries: a migration failure
means Postgres answered and the schema is wrong, and a malformed redis URL is a
config error — neither is repaired by waiting. Services that boot health-only
from **absent config** (feed-handlers without Alpaca keys, mcp-server without
its tokens, bot-runtime without a spec path) are untouched, because a credential
that was never supplied does not arrive by waiting.

**`O-2a` is CLOSED — the order ticket has been seen.** 2026-08-12, real browser,
armed cluster, logged in as an admin operator at `/trading`. The ticket renders
in full: Instrument (all five registry ids — `AAPL.US`, `BTC-USD.X`, `ETH-USD.X`,
`SOXL.US`, `SPY.US`), Side, Order type (market/limit/stop/stop_limit), Size is
(quantity/notional), Size, Time in force (day/gtc), the bracket checkbox, and a
`Review order` button. Not merely painted: selecting `BTC-USD.X` and entering
`0.0005` cleared the inline `quantity is required` error and flipped
`Review order` from disabled to enabled, so the controls, validation and submit
gate are all live. No order was placed — the path was already proven below, and
this entry was only ever about the pixels.

**`O-2` was narrowed to `O-2a` by that proof.** On 2026-08-12 a full order round
trip was driven through the UI's *own* server functions (`/api/place_order`,
`/api/close_position`), past `require_same_origin` and the CSRF guard, into
core-api, risk, and Alpaca: bought BTC-USD.X 0.0005 filled at 64064.896, closed
0.00049875 at 64008.55 (the 0.25% in-kind fee shave), account left flat. Path
and pixels are now both verified.

**`O-1` is closed and was never a defect.** See below.

This file being nearly empty is a statement about this file, not about the
platform. `PLAN.md`'s legacy decommission checklist is still entirely unticked,
and the items under its "Nice-to-haves" heading are unstarted features rather
than defects. Neither belongs here; both are part of the honest answer to "what
is left".

## `F-51` — FIXED 2026-12-22 — a bot's limits counted every position in the account

`max_positions` and `max_gross_exposure` counted holdings the spec does not
trade, so one hand-bought share of BRZE kept `soxl-us-fa0a` out of all 25 of
its entries in two months, logging only "no order". The driver now gives the
interpreter only positions in the spec's own symbols, and a blocked entry logs
what blocked it. Record:
`docs/verification/2026-12-22-f51-bot-limits-own-symbols.md`. What is still
shared on one symbol is `F-52`.

## `F-40` — FIXED and verified on the paper host 2026-10-21 — a restarted runner skipped the bucket it was owed

**Fixed by #284** (`e0215b5`). Warm-up hands the newest stored bucket to the live roller even when it has ended (`warmup::SeedBuilder::finish`), and the next minute decides it as it would have without the restart. A bucket whose closing minute ended before boot is only warmed, so no decision is repeated (`driver::Buckets`).

**Verified on the paper host 2026-10-21** (`docs/verification/2026-10-21-f40-owed-bucket.md`):
- Both runners restarted at 00:44Z between the two sessions (`2095b0c`, `devbox/f40-overnight`), and each logged the owed bucket: SOXL Tuesday's 960-minute extended day, AAPL Tuesday's 19:45Z bucket.
- `soxl-us-c48c` decided Tuesday's bar at 08:01:00Z, and `aapl-us-f1fd` the 19:45Z bucket at 13:31:00Z. Each decided once, with no order (an exit while flat, an entry while holding).
- Before the fix (2026-10-19), the same SOXL runner restarted Sunday 22:24Z and never decided Friday's bar.

**The open row, as it stood:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-40` | **A daily bot skips a day's decision when its runner restarts between that day's last minute and the next session's first.** Warm-up treats a bucket that has ENDED as complete history and replays it with every intent discarded (`bot-runtime/src/warmup.rs`, `finish`). Live, the same bucket is decided only when the next bucket's first bar arrives. So after a restart in that gap the finished bar reaches the engine silently, and the next live bar finds no open bucket to close. Seen 2026-10-19: `soxl-us-c48c` v2 restarted Sunday 22:24Z (the #252 deploy) and logged no decision for Friday 10-16's bar at Monday's first pre-market bar (devbox-diagnostics run 39259220037: boot, warm-up of 600 daily bars, then no `bar closed` line; heartbeat current, no order, no refusal). By the same rule an intraday spec would lose only the session's last bucket (inferred, not observed); a `1d` spec loses the whole day. **Fixed in code 2026-10-20, without persisting anything.** Live, a bucket is decided only when a later bucket's first minute arrives, so the newest stored bucket has never been decided. Warm-up now hands it to the live roller even when it has ended (`warmup::SeedBuilder::finish`), and the next minute decides it as it would have without the restart. One guard keeps this from repeating a decision: if the minute that closes it ended before the runner booted, the previous runner may have received it (the store lags the feed), so the bucket is only warmed (`driver::Buckets::minute`). A proptest replaces the runner at random moments, mid-session and between sessions, and checks that the two runners decide exactly what one uninterrupted runner does. **Verify on the paper host** before marking FIXED: a daily runner restarted after its bucket ends (00:00Z) logs `warm-up: the newest stored bucket has ended but was never decided`, then a `bar closed: decision` for that day at the next session's first minute. Unchanged: when the store lags the feed by more than a bucket at boot, a replayed bucket closed less than 10 minutes before boot can still be decided by both runners, as before. | Any restart of a runner outside its session: an evening or weekend `deploy-devbox`, a node reboot, a strategy-controller rollout. |

## `F-42` — FIXED and verified on the paper host 2026-10-20 — the after-hours board had no volume column for its first half hour

**Fixed by #279** (`10cdab0`). `volume_spans` takes the current minute and leaves out a span that has not started, so before 16:30 ET the scanner no longer asks for half-hour bars that start in the future, which Alpaca refused with a 400 and which failed the whole volume read.

**Verified on the paper host 2026-10-20 20:00Z–20:39Z** (`docs/verification/2026-10-19-scanner-windows.md`, "F-42 on the host", build `e0215b5`):
- All 27 after-hours passes from 20:00:36Z to 20:29:50Z published (300 ranked, `failed_batches` 0) with no "window volumes unavailable" warning. That warning is the only path to a board without volumes. On 10-19 all 26 passes in the same half hour had it.
- At 20:39Z (16:39 ET) the board's top 10 all carry `window_vol` (paper-run `ah-check`, run 39493817536). That read came after 16:30 ET, so the before-16:30 evidence is the log.

**The open row, as it stood:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-42` | **The after-hours board has no volume column for its first half hour.** After hours the scanner sums minute bars from 16:01 to 16:29 ET and half-hour bars from 16:30 with no `end`; before 16:30 the second request starts in the future, Alpaca refuses it with a 400 "end should not be before start", and the one refusal fails the whole volume read. On 2026-10-19 all 26 after-hours passes from 20:00:56Z to 20:29:14Z published without `window_vol` (and so without `vol_x_adv20`); from 20:30:39Z the column was back (`docs/verification/2026-10-19-scanner-windows.md`, probe `ah-vol`). **Fixed in code** (`volume_spans` leaves out a span that has not started); verify on the paper host at the next after-hours session after the deploy before marking FIXED. | The after-hours board from 16:00 to 16:30 ET, the half hour after earnings releases when its volume says most. |

## `F-43` — FIXED and verified on the paper host 2026-10-20 — a stock split never reached the ledger

**Fixed by #284** (`e0215b5`). Reconcile walks Alpaca's `SPLIT` activities from inception every pass (`ingest_splits`, before the divergence check) and records each leg, signed as given, as a `position_adjustments` row of kind `KIND_SPLIT`, so `net_position` moves by exactly what the broker's position moved. FIFO rescales the open lots by added/removed instead of selling them, so a lot keeps its cost and its owner.

**Verified on the paper host 2026-10-20 16:05Z–16:15Z** (`docs/verification/2026-10-20-f43-split-ledger.md`, build `e0215b5`):
- core-api's first reconcile pass after the deploy logged "recorded split leg" for both AMTD.US legs (`-10` and `0.166666667`, the captured page's two activity ids) and "split ingest wrote rows" with `inserted: 2, errors: 0`.
- From that pass through 16:15:30Z, ten passes, none logged "ledger disagrees with broker truth"; before the deploy all 14 passes from 13:15Z to 13:28Z did (AMTD.US, ledger `10`, broker `0.166666667`). Later passes re-read both legs and insert nothing.
- core-api restart count 0. FIFO's lot rescaling is covered by #284's tests, not by this read: AMTD's lot is still open.

**The open row, as it stood:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-43` | **A stock split never reached the ledger.** Reconcile ingested only fees (`CFEE`, `FEE`) and funding (`JNLC`) from Alpaca's activities, never a corporate action, so a position held through a split kept its pre-split share count for good. Found 2026-10-20 on AMTD: 10 shares bought 2026-10-19 at $25, then Alpaca applied AMTD's 1:60 reverse split (`SPLIT`/`RSPLIT`, two legs: REMOVE `-10`, ADD `0.166666667`) and the account held 0.166666667 at a $0 cost basis. core-api's ledger still said 10 and warned every minute ("ledger disagrees with broker truth"); the ledger feeds the overnight-gap gate, sizing and realized P&L. (Alpaca applied the split to shares bought on the ex-date at the post-split price, which looks like a paper-account quirk; by the operator's choice, 2026-10-20, the ledger follows broker truth regardless.) **Fixed in code 2026-10-20:** reconcile walks `SPLIT` activities from inception (`ingest_splits`) and records each leg, signed as given, as a `position_adjustments` row of kind `KIND_SPLIT`, so `net_position` becomes the broker's quantity; FIFO rescales the open lots by added/removed instead of selling them, so a lot keeps its cost and its owner. Golden: the captured AMTD page (`tests/fixtures/alpaca_activities_split_amtd.json`). **Verify on the paper host** before marking FIXED: after the deploy, reconcile logs "recorded split leg" twice and the AMTD divergence warning stops. | Holding any position through a split; on the paper account, AMTD since 2026-10-19. |

## `F-41` — FIXED and verified on the paper host 2026-10-19 — reverse splits topped the scanner's board as fake movers

**Fixed by #274** (`1036c90`). The scanner reads the day's splits from Alpaca's corporate actions at each window's first pass and puts the reference session on today's share basis: the close times old/new, the volume times new/old. An adjusted row publishes `"split": "1:60"`, shown as a tag on the board. The endpoint's `start`/`end` select by processing date, not ex-date, so it is queried over the following week and filtered to today's ex-date.

**Verified on the paper host 2026-10-19 16:16Z–16:21Z** (`docs/verification/2026-10-19-f41-split-board.md`, build `d3f1920`), on the same day's splits:
- The scanner logged "read today's splits", 6, and every pass published with `split_adjusted: 5`. INNI (1:200) is not scanned: Alpaca has no SIP snapshot for it.
- The regular board's top 10 holds no split symbol. FRGT ranks #199 at −10.38% and GP #257 at +9.32%, both tagged, each with its reference close on today's basis.
- AMTD, CAPS and OBAI, the morning's #1–#3 at +5,164%, +3,107% and +1,913%, moved −2.42%, +3.83% and +0.46% on today's basis: under the board's 8.55% floor, so not ranked.

**The open row, as it stood:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-41` | **Reverse splits top the scanner's board as fake movers.** The snapshot's previous close (`prevDailyBar.c`, or `dailyBar.c` before the open) is unadjusted, so on a split's ex-date the gap is today's post-split price against the pre-split close. On 2026-10-19 the regular board's top five were all reverse splits with that ex-date (Alpaca corporate actions): AMTD 1:60 ranked +5,164% (split-adjusted −12.3%), CAPS 1:30 +3,107% (+6.9%), OBAI 1:20 +1,913% (+0.6%), FRGT 1:10 +877% (−2.3%), GP 1:5 +391% (−1.9%); none had `adv20` (new CUSIPs). A forward split would rank as a crash the same way. A fix: read the day's splits once (Alpaca `/v1/corporate-actions`, ex-date today) and either divide the reference close by the ratio or count the symbol unrankable with its reason (`docs/verification/2026-10-19-scanner-premarket.md`). **Fix in review: #274** (adjusts the reference session to today's share basis and tags the row `split 1:60`); verify on the paper host before marking FIXED. | Every split's ex-date: the board's biggest "movers", and the operator buying them from it (#230: GP, CAPS and AMTD this morning). |

## `F-26` (resting half) — ACCEPTED by the operator 2026-10-15 — a part-filled bracket entry that keeps resting has no active stop for its filled shares

**Operator decision 2026-10-15:** keep it as is. In the operator's words: "if it's still filling it's hard to stop out an order". Two other options were offered and declined:
- (a) a stop for the filled part, cancelled when the entry completes. Unmeasured: what Alpaca does when the legs activate beside it, on a long and on a short.
- (b) an automatic cancel of the remainder after N seconds. This would change the entry.

**What stands instead:**
- **It is visible.** The protection view reads "still filling", and the sweep logs and counts it (`protective_stop_uncovered_positions_total{reason="entry_still_filling"}`).
- **The operator controls it.** Cancelling the remainder now protects the filled shares within seconds: the cancel half of `F-26`, and `F-37`.
- **Bots are not exposed.** bot-runtime's regular-session entries are market brackets, filled in milliseconds, and its out-of-hours limit entries take the post-fill stop shape.

Measured on paper 2026-10-15 (`docs/verification/2026-10-15-f26-partial-bracket-legs.md`): while a bracket buy limit for 5 had filled 3, both legs were `held` for the full 5.

**The open row, as it stood:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-26` | **A partly filled bracket or OTO entry that keeps resting: its filled shares have no active stop until it completes or ends.** *(Narrowed 2026-10-15; the cancel and expiry half is FIXED, see its section below.)* Measured on paper (`docs/verification/2026-10-15-f26-partial-bracket-legs.md`): while a bracket BUY LIMIT for 5 has filled 3, both legs are `held` for 5, and the sweep leaves the 3 to them (`plan::armable_qty` subtracts the pending fill, since a stop placed now would leave more stop than position once the legs activate for the full 5; on a short, enough to flip it long). It is visible, not silent: the sweep logs it, `protective_stop_uncovered_positions_total{reason="entry_still_filling"}` counts it, and `GET /positions/protection` reads "still filling". **Narrower than first filed:** bot-runtime's regular-session entries are MARKET brackets (`sink.rs`), where the window is milliseconds, and its out-of-hours limit entries are not brackets (post-fill shape). So a resting part-filled bracket is the operator's or the service token's limit bracket. Cancelling its remainder now protects the filled shares at once. **Options, for the operator:** (a) a stop for the filled part, cancelled when the entry completes; unmeasured is what Alpaca does when the legs activate beside it (refused for want of `qty_available` on a long, or doubled on a short until our cancel lands); (b) cancel the remainder of a part-filled bracket after N seconds, which changes the entry; (c) accept it as visible and operator-controlled. Found by the `F-20` design (2026-10-10). | An operator's bracket BUY LIMIT that fills in part and rests: the filled shares carry no active stop. |

## `F-38` — FIXED and verified on the paper host 2026-10-15 — a daily strategy's runner was OOM-killed at every boot by its warm-up

**Found on the paper host 2026-10-15.** `soxl-us-c48c` v1 was activated about 14:05Z. Its runner was `OOMKilled` 28 times, each about 1 s after logging "booting with a loaded spec", until the operator deactivated it before 17:02Z. It never reached the bar loop, so it never traded.

**Why:** the warm-up seed window is calendar time: 600 bars × the bar's minutes × 8.
- For `1d` that is about 13 years, so the window reaches every stored minute: three years since the `gap-stats` backfill (`--days 1095`).
- `marketdata_store::fetch_bars` read them with `fetch_all`. All of them, plus every converted bar, were held at once before `split_seed` kept 600.
- Reproduced locally with the real binary, a `1d` SOXL spec and 752,278 stored minutes (305,638 regular session): peak RSS **275 MiB**, above the runner's 256 Mi limit.
- `1h` reaches about 200 days; shorter bars far less.

**Fixed:**
- `marketdata_store::for_each_bar` hands over `fetch_bars`' bars as each row arrives: the same query, order and session filter, with nothing held. `fetch_bars` is now built on it.
- The warm-up streams into `warmup::SeedBuilder`. It holds only the newest 600 ended buckets, the bucket being rolled and that bucket's minutes.
- `split_seed` is the builder over a slice.

**Measured** on the same data and spec: peak RSS **70 MiB**, with the same seed (305,638 minutes, 600 daily bars, 268 minutes of the open day).

**Tests:**
- A proptest checks the streamed seed against the pre-fix slice algorithm, kept verbatim as the oracle, over all five timeframes.
- A long `1d` history keeps 600 days and one open day.
- A Postgres-gated test checks that `for_each_bar` returns what `fetch_bars` returns, in order and session-filtered.
- Each of two mutations (dropping the ended bucket's flush; dropping the 600 cap) fails two tests.

**Verified on the paper host** (`docs/verification/2026-10-15-f38-warmup-oom.md`; `262059f`, deployed 18:25Z). The operator re-activated `soxl-us-c48c` at 18:32Z.
- The controller rolled its runner onto `262059f`; the pod started 18:33:01Z.
- It logged "warm-up: engine seeded from history" a second later: 294,943 minutes, 600 daily bars, 229 open-day minutes.
- Restart count 0 after 51 minutes and 65 Mi in use, against 28 OOM kills at the same step before.
- Its heartbeat reports v1 running.

## `F-37` — FIXED 2026-10-15, swept on paper — a cancel that lost the race to a bracket entry's last fill left the position without legs until the next sweep

**Found by `F-26`'s paper runs** (`docs/verification/2026-10-15-f26-partial-bracket-legs.md`). Three of the five part-filled bracket entries cancelled on 2026-10-15 completed before the cancel landed. Alpaca then cancelled the completed entry's legs, 0.19 to 1.1 s after the fill; core-api sent no cancel for them. The entry's fill trigger had already run at the fill and rightly trusted the then-live legs. So the 5 shares waited for the periodic sweep (`RECONCILE_INTERVAL_SECS`, 60 s by default): unguarded for 42.0 s, 18.4 s and 58.5 s. Reached by any cancel of a resting bracket entry that races its fill: the operator's cancel, `POST /positions/{id}/cancel-orders`, a bot's `POST /orders/working/cancel`.

**Fixed:** an order with no protection row of its own that ends cancelled or expired (a bracket leg's id is the broker's) now sweeps its instrument at once.
- How: `protect::protect_after_order_ended`, `plan::ended_unfilled`, `db::order_brief`.
- It uses the same sweep as `F-26`, waiting for the order list to catch up first.
- It runs in a task of its own, so a burst of cancels cannot stall the OMS consumer; the periodic sweep stays the backstop.
- A position still guarded reads covered, so nothing is doubled.

**Tests:** two `protect_sweep_it` cases (a leg cancelled after its entry filled, with a lagging list, arms 5; a cancel beside a guarded position places nothing, and a working order costs no broker call). Each fails under its mutation. **Paper (run 38757072258, `80c33ea`):** both legs' cancels swept the instrument within a second and found it covered; the scenario's own cancel of the protective stop was re-armed in 1.8 s (an operator who cancels a bot position's orders meets the re-armed stop almost at once; the close route cancels it under the lock, unaffected).

## `F-26` (cancel and expiry half) — FIXED and verified on paper 2026-10-15 — a bracket entry cancelled part filled waited a sweep pass for its stop

**Measured on paper 2026-10-15** (`docs/verification/2026-10-15-f26-partial-bracket-legs.md`, run 38744285239, frames in `services/core-api/tests/fixtures/F26_ORDERS_PROVENANCE.md`). A bracket BUY LIMIT for 5 AAPL filled 3 and was cancelled. Alpaca cancelled both legs 2 ms after the parent, so the 3 shares had nothing resting. **The fill trigger skipped every ATTACHED entry**, on the premise that its bracket rests the instant it fills. That premise is false for an entry cancelled or expired part way. So the sweep armed the 3 on its next pass, 24.6 s later. **Also latent:** `plan::coverage` counted any live leg of a dead parent as active. Legs still `held` under a cancelled or expired parent are what a read sees in the 2 ms between the two cancels, or after an expiry nobody has measured. They read as covering, so the sweep answered `BrokerHolds` while nothing guarded the shares.

**Fixed:**
- `plan::attached_entry_ended_part_filled`. For such an entry, the fill trigger runs the sweep's own pass over the instrument at once (`protect::sweep_now`, `db::sweep_group`). That pass reads the broker under the instrument lock, so surviving legs still count and nothing is doubled.
- `plan::coverage` treats a paired group's live legs as dormant when they are ALL `held` under a cancelled or expired parent, with nothing pending. Legs past `held` (the captured active shapes: take-profit `new`, an OTO's stop `new`) still guard.
- The protection view's reason and the sweep's WARN no longer call such a leg "still filling".
- **The order list lags the trade stream** (paper run 38750008791: still `partially_filled`, legs `held`, 0.9 s after the stream's `canceled`, so the fill trigger's first sweep armed nothing). The fill trigger now re-reads the list every 500 ms until it shows the entry ended, within `FILL_PROTECTION_LIST_CATCH_UP_MS` (5 s), and counts `protective_stop_list_lag_unresolved_total` when the bound runs out (`protect::await_list_catch_up`, `plan::listed_live`).

**Tests:**
- `tests/f26_frames_golden.rs` (4, on the captured frames);
- units and the extended coverage proptest in `plan.rs`;
- six `protect_sweep_it` cases, two of them for the list's lag.

Each mutation fails at least one of them. A further race, a cancel that loses to the entry's last fill, is `F-37`. **Verified on paper** (run 38757072258, `80c33ea`): a bracket buy limit for 5 that filled 4 and was cancelled had a 4-share stop at the bracket's level 2.1 s after the fill trigger, against 24.6 s before the fixes. **Paper after the deploy:** in the record.

## `F-29` — FIXED and verified on paper 2026-10-15 — a bot's dollar-sized buy was not gap-checked

**Operator request 2026-10-15 ("fix the overnight gap check for f-29")**, reversing the 2026-10-10 choice to keep DCA unchecked. **Fixed** (`submit::gap_gate`): an order is sized by its `qty`, else its `notional` (`OrderSize`); a notional's shares are `notional / price` at the gate's own price (the limit, else the quote's higher side, else a current bar), so a buy's own exposure is its dollars. The projected position, the held shares at the market (`F-27`), the reducing-order allowance (`F-28`), and the bot refusal / operator warning are unchanged. An order the gate cannot price is `NoPrice` or `StalePrice`, as a share-sized one is; `NoSize` is now an order with neither size. The refusal names the dollars (`$20000 SOXL.US`). Tests: units for `order_size`, `shares` and the label, and a proptest that from flat a notional buys exactly its dollars of exposure; `gap_gate_it` (17): a bot's $20,000 SOXL buy refused at its ask (2,888 against 1,616.67), $5,000 placed, the same $5,000 refused beside 60 held (1,641.25), the operator's $20,000 warned and placed, an unpriceable one `NoPrice`. Mapping a notional back to `NoSize` fails four of them. bot-runtime logs and counts a refused DCA buy (`buy submit failed`) as it does a refused entry; it does not retry. `f28.sh` could build its over-budget long only because dollar buys were unchecked, so it is marked superseded; `f27.sh` stays within budget and still runs. **Verified on paper 2026-10-15** (`f29.sh`, build `d2ae466`, `docs/verification/2026-10-15-f29-notional-gap-check.md`): a service-principal SOXL buy of $53,943.81 from flat, and one of $24,000 beside a held $24,000, were refused with the gap code and their dollars named; the first $24,000 was placed, priced at the quote, with `NoSize` at 0. The before, both $24,000 buys placed unchecked to a breach, is `F-28`'s record of 2026-10-14.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-29` | **A dollar-sized (notional) bot buy is not gap-checked: operator choice, 2026-10-10.** bot-runtime's DCA buys are `notional` market orders (`sink.rs`, `build_buy_body_tagged`), and the gate sizes the resulting position by `qty` only, so it answers `NoSize`: allowed and counted (`overnight_gap_unknown{reason="NoSize"}`). Pricing one as notional / price was designed for `F-22` and declined by the operator, who kept DCA unchecked. Recorded so the gap is a choice on file, not a surprise: a DCA spec can build an over-budget position one buy at a time, and the trading screen's Overnight gap column is then the only place it shows. Revisit if a DCA spec trades a high-gap equity. | A DCA spec's notional buy of SOXL beside an over-budget position: placed, `NoSize` counted. |

## `F-36` — slow-client loss FIXED 2026-10-15; short minutes repaired from REST nightly, FIXED 2026-10-16 and VERIFIED on the host 2026-10-17 (first run replaced every differing bar) — feed-handlers fell behind SIP and Alpaca dropped it, losing the backlog

**Cause, from the paper host's own data for 2026-10-14** (`docs/verification/2026-10-15-f36-slow-client.md`): every live bar folded exactly the prints md_trades holds, so no print arrived late; the missing prints never reached the bus. feed-handlers produced one print at a time and awaited each acknowledgement, 161 prints a second against Redpanda; the closing hour carried 153 a second on average, receive lag reached 175 s, and 23 stream-wide silences of 2–177 s each ended in a fresh print. Alpaca drops a client that slow (`407 slow client`), and with `BACKFILL_ENABLED` unset the backlog was lost.

**Fixed:** (1) `Producer::enqueue` and `connect_pipelined` (one request in flight per connection, so order holds across retries); feed-handlers' `publish::Publisher` queues trades, corrections and backfilled prints and counts each outcome in its own task, so the socket is never read at the broker's pace: 5,000 prints in 28 ms against 31 s. (2) `BACKFILL_ENABLED=true` in the devbox overlay: a reconnect fetches its missed window over REST. (3) Every trade and bar flush rebuilds a consolidator bar whose minute holds more delivered prints than it was emitted from (`corrections::rebuild_late`), so a backfilled or late print reaches storage's bar. Tests: a unit test that publishing never waits for the broker, the broker-backed ordering and throughput test, five corrections ITs, each failing with its change removed. Not covered: a feed-handlers restart (new process, no gap tracker); the rolling update overlaps the pods. **Live check, 2026-10-15 session** (`docs/verification/2026-10-15-f36-slow-client.md`):
- The closing hour's p99 receive lag was 1.65 s, against 152 s on the 14th, on 25% more prints.
- No stream silence inside the regular session except Alpaca's own 75-minute outage (16:56:33–18:11:45Z), against 23 on the 14th.
- No bar holds fewer prints than storage does. The four pre-market minutes with late prints were all rebuilt by `rebuild_late`.
- p99 passes a second in the open and closing hours.

**REST comparison, 2026-10-16 00:40Z** (same record): **not equal yet.**
- 11–16 minutes per equity on the 15th were short, against 31–34 on the 14th: about 2% of live minutes. `stored_beyond_bar` was 0, so the rebuild left nothing behind.
- MSFT's two correction minutes and the four rebuilt pre-market minutes equal Alpaca's.
- Ten minutes diffed print by print against Alpaca's REST trades: every stored print is one of Alpaca's (exchange and trade id), so the shortfall is only prints that never arrived. Two causes:
  - **Deploy handovers.** Every deploy of the day shows up as a short minute. The 14:34 and 18:13Z controls lost 5 and 3 prints in a quarter second inside the rollout. feed-handlers has no `preStop` delay, its `/readyz` does not wait for the subscription, and a new pod has no gap tracker to backfill from.
  - **Whole frames never delivered.** Runs of 2–282 consecutive prints were lost in bursts: the open (SOXS 13:30 lost 16% of its prints), 13:39, 13:46, 16:35, the closing ten minutes (SOXS 19:59 lost 23% of its volume), and the closing cross (SOXS 20:00 lost NYSE Arca's 56,978-share closing print, 81% of the minute).
    - Most runs fall when receive lag exceeds a second, but some come at 40–97 ms.
    - feed-handlers logged no produce failure, parse error or reconnect for the evening minutes, so the prints did not reach its socket reader. Where Alpaca drops them is not visible from here.
- Alpaca's own outage (16:56–18:11Z on the 15th) is not in its REST bars either: the run wrote no bar for any minute of it.

**Fixed in code 2026-10-16: the nightly repair** (operator choice: "go with (a), the nightly fix"). A live stream cannot recover what Alpaca does not send, so the nightly backfill now replaces each differing live SIP bar with Alpaca's (`backfill --repair-live`, passed by the gap-stats CronJob).
- `compare_page` counts a REST page against the live bars as before, then `replace_live_bars` writes REST's open, high, low, close, volume and trade count over each differing minute.
- It clears `emitted_trade_count`, and that is what keeps the repair. The consolidator rebuilds a stored bar from md_trades only while that column is set, and md_trades holds just the short live fold, so a later correction would otherwise put the short bar back.
- A cleared row also counts as the tool's own: the next night's overlap does not count it as live again, and `--resume` may anchor on it.
- Only a row still carrying `emitted_trade_count` is touched, so a second run changes nothing. It works on a compressed chunk (TimescaleDB 2.17.2, checked by hand).
- The bus bar a live strategy saw is unchanged; storage converges the next night.
- The log line's `replaced` says how many bars were replaced per equity.
- Tests:
  - `repair_live_replaces_only_a_differing_live_bar_once` (Postgres): counted first, with the attribution still reading the live fold; only the short live bar becomes REST's; a matching live bar and a backfill-written bar are left alone; the next night writes nothing. Four mutations each fail it: keeping `emitted_trade_count`, dropping the guard, replacing before attributing, ignoring the flag.
  - `the_cronjob_args_parse_and_repair_live_bars`: fails without the flag in the manifest.
  - The consolidator's `a_rest_backfilled_bar_is_never_rebuilt_or_dropped` and `a_rest_bar_is_never_rebuilt_from_late_prints` already pin that a row without `emitted_trade_count` is never rebuilt.
- **First host run, 2026-10-17 00:40Z: `replaced` = `differed` for every equity.**
  - AAPL 58, SPY 56, SOXL 62, SOXS 61, MSFT 63 bars over the 14th–16th, from a window starting 10-13 19:57Z.
  - SOXS 10-15 19:59 now reads Alpaca's 608,626 shares in 2,305 trades, with `emitted_trade_count` cleared. md_trades still holds the 1,823 prints the stream delivered.
  - Record: "Nightly repair, first run" in `docs/verification/2026-10-15-f36-slow-client.md`.
  - The next run is Monday 2026-10-19 20:40 ET. `--resume` now anchors on the replaced bars, so its overlap with this run is the 16th only.
- **Second host run, 2026-10-20 00:40Z: `replaced` = `differed` again, but the 16th was not clean.**
  - AAPL 10, SPY 13, SOXL 9, SOXS 7, MSFT 12 bars were replaced over the 16th and 19th, from a window starting 10-15 20:00Z. SOXS 10-15 19:59 still reads 608626 / 2305.
  - The 16th showed 18 new differing minutes, none the first run listed.
  - Our prints did not change and carry no correction. Alpaca's bars did: where the print can be named, Alpaca's bar now leaves out an average-price, qualified-contingent, prior-reference or derivatively-priced trade it held on 10-17. For example, MSFT 10-16 18:25 dropped a 500,000-share `@,7,V` print.
  - The 19th has the usual open and closing minutes, plus 15:56 and 17:43 in session, none at a deploy's minute.
  - So the repair follows Alpaca's bars as they stand at each night's read, and each day is read twice. Whether that closes F-36 is the operator's call.
  - Record: "Nightly repair, second run" in `docs/verification/2026-10-15-f36-slow-client.md`.
- **The deploy handover, fixed in code 2026-10-16** (operator: "do the deploy handover fix too"). feed-handlers rolls with a surge pod, and Kubernetes stopped the old pod as soon as the new one read ready, which was as soon as it served, before its Alpaca socket was live.
  - feed-handlers now boots deferred (`run_service_deferred`). Its feeds start at once, but `/feeds` and `/readyz` wait until each armed Alpaca market-data stream has read its first frame after subscribing (`ready.rs`), which is Alpaca's `subscription` answer and comes out of hours too.
  - The SDK's `subscribe` only sends the request, so the "feed authenticated and subscribed" line is not proof.
  - The wait is bounded by `FEED_READY_MAX_WAIT_SECS` (default 60): an outage, or the connection limit refusing the surge pod's socket, must not hold a deploy. A stream task that ends stops being waited for.
  - The pod spec adds a 5 s `preStop` sleep, so the two pods overlap rather than meet. A print both deliver is kept once (the aggregator per bar by exchange and trade id; md_trades by its unique key). core-api reads `/feeds` through the Service, which routes only to ready pods, so the old pod answers until the new one is ready.
  - Tests:
    - `ready` units: bounded, one deadline for every stream, an ended task released, marking idempotent.
    - `a_stream_is_ready_on_alpacas_answer_to_its_subscribe_not_before`: the real `run_stream` against a stand-in Alpaca socket. Two mutations each fail it: no mark, and marking at the send.
    - The real binary, run three ways:
      - unarmed: ready at once;
      - armed but unreachable: 503 for the 4 s bound, then ready with a warning;
      - against a stand-in Alpaca socket holding its answer 3 s: subscribe sent at :32.55, ready at :35.55, when the answer came.
  - **On the paper host** (`4e7d0c0`, deployed 02:43Z 2026-10-16; devbox-diagnostics run 38842375371): the new pod logged "feed authenticated and subscribed" at 02:42:37.154 and "every armed Alpaca market-data stream is live; ready" at 02:42:37.227, on Alpaca's answer. The routes mounted after that.
  - **In market hours, 2026-10-16:** four deploys (about 15:21, 15:35, 16:16 and 16:54Z), and that night's comparison lists no differing minute at any of them. On the 15th, every deploy left one.
    - The 16th's eight differing minutes are the same for all five equities: the open, the closing minutes and cross, and 16:13, 17:41 and 18:08, at no deploy.
    - The 15:35Z rollout started `main`'s pod without the readiness gate; only the old pod's `preStop` covered it. One night shows these four lost nothing, not that no deploy can.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-36` | **About 7% of live SIP minutes are short of prints, so those stored bars are not Alpaca's.** The first nightly comparison (`F-25`; `docs/verification/2026-10-14-f25-live-sip-bars.md`) matched 2,000 of 2,158 minutes across the five equities exactly. Every differing minute it logged had live volume and trade count below Alpaca's REST bar, never above, and prices were equal in 23 of 25; the same five minutes led every symbol's list, so the cause is an event on the whole stream, not the condition table. Three ways a print misses its bar, from the code: the aggregator closes a minute on the next minute's first print or the first 10 s flush after it, with no grace, and refuses a later print for it (`AlreadyEmitted`) though md_trades stores it; a stream reconnect's REST backfill lands after the minute closed ("Not repaired", `services/feed-handlers/src/backfill.rs`); a feed-handlers restart starts with no gap tracker. Two of the five logged minutes are deploy minutes (11 deploys that day), two match nothing. Nothing rewrites a stored bar but a vendor correction, and the nightly backfill cannot replace a live one (`ON CONFLICT DO NOTHING`), so the short bar is what gap-stats, backtests, the factory and bot warm-up read. Next: the comparison now classes every differing minute by direction and by whether md_trades holds the missing prints (`compare::Tally`); the 2026-10-15 run classes the 14th's minutes and the 15th's. Candidate fixes, chosen by that split: (a) the nightly backfill replaces a differing live SIP bar with Alpaca's, so storage converges whatever the cause (the bus bar is untouched); (b) the consolidator re-derives a stored bar from md_trades when md_trades holds more volume prints than the bar folded (the corrections path, extended to late prints); (c) a short grace before a minute closes. | A stream reconnect, a restart, or a print arriving after its minute closed; on 2026-10-14, 30 to 34 minutes per equity. |

## `F-16` — FIXED 2026-10-14 (both halves), verified on the paper host — nothing at the network layer kept a bot from a broker

**The build-time half** (2026-10-03): `scripts/check_vendor_isolation.py`
fails CI if a bot, UI or controller crate links a vendor client. See the
original row.

**The runtime half** (2026-10-14): `deploy/k8s/base/networkpolicy.yaml` holds
six workloads to an egress allow-list:
- bot runners (strategy-controller's managed-by label) and the bot-runtime
  anchor;
- mcp-server, web-ui and gateway;
- strategy-controller.

Each may reach its in-cluster dependencies, DNS and NTP; strategy-controller
also reaches the API server. Every devbox deploy proves it with
`deploy/runners/check-egress-policy.sh`. On the paper host the policy is
enforced by k3s's kube-router: a bot-runner-labelled pod reached core-api
(200), and neither Alpaca nor a public host (000)
(`docs/verification/2026-10-14-f16-egress-policies.md`).

The first run caught a new pod's first second, before its rules were
programmed: Alpaca answered 401. The check now waits 15 s. A starting runner
has the same window, harmlessly, because it links no broker client.

agent-runner is not covered: it must reach LLM providers over HTTPS, which an
IP policy cannot tell from a broker. It stays on the build-time half.
Writing this found `F-35`.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-16` | **FIXED 2026-10-03 (build-time half)** — `scripts/check_vendor_isolation.py` runs in CI (`rust` job) and fails if `bot-runtime`, `agent-runner`, `web-ui`, `mcp-server`, `strategy-controller` or `gateway` links `alpaca-rs-client`, `massive-rs`, `finnhub-client-rs`, `fred-client-rs` or `context-sources`, or if anything but `agent-runner` links `llm`. Each crate is resolved on its own, as the image build compiles it. **Writing it found the property already broken:** `marketdata` linked `alpaca-rs-client` unconditionally, so `backtester` (three decimal helpers) and through it **agent-runner** carried a broker client; the Alpaca normalizer is now behind `marketdata`'s `alpaca` feature (feed-handlers and replay enable it). NetworkPolicies remain unwritten — the runtime half is still open. Original entry: **The order-path containment guarantee has no runtime enforcement.** `docs/architecture/OVERVIEW.md` and `DECISIONS.md` both stated bots reach only the bus and core-api "NetworkPolicy-enforced" — for 881 commits, while **`grep -rn NetworkPolicy deploy/` returned nothing and no such resource has ever existed** (both docs corrected 2026-10-01 to describe what actually holds). Principle 2 is upheld today by the **dependency graph**: `alpaca-rs-client` is linked only by `crates/marketdata`, `services/core-api` and `services/feed-handlers`, so `bot-runtime`, `agent-runner`, `web-ui`, `mcp-server` and `strategy-controller` cannot reach a broker. That is a build-time property — **one added dependency silently removes it, nothing at the network layer would stop the traffic, and no test asserts it.** Two candidate fixes, both real: write the NetworkPolicies the docs assumed (k3s ships Traefik + flannel; confirm the CNI enforces policy before trusting them), and/or a CI assert in the `live-readiness`/`check_overlay_policy.py` spirit that fails if a forbidden crate gains a vendor dependency. The CI assert is the cheaper of the two and catches the likelier regression. | Add `alpaca-rs-client` to `bot-runtime`'s `Cargo.toml`; nothing fails. |

## `F-35` — FIXED in code 2026-10-14 — bot runners named a ConfigMap kustomize never creates

**Found while writing `F-16`'s egress policies** (2026-10-14): the survey of
what each workload reaches noticed the runner's `envFrom`.

**Fixed** in strategy-controller. It reads the ConfigMap name off the anchor
`bot-runtime` Deployment, the way it already reads the image
(`k8s::runner_template`). kustomize rewrote the anchor's reference to the
hashed name. A new runner names it (`deployment_spec`). A runner whose
ConfigMap differs from the anchor's is rolled onto it, with its image, in one
`Recreate` patch that sets `envFrom` whole (`roll_patch`). The literal
`trading-config` a runner carries today is such drift, so the first pass
after this deploys moves every runner onto the live config.

When the anchor cannot be read, a new runner still names the unhashed
fallback, and nothing is rolled, as the image fallback already behaves. That
is logged as a WARN.

The paper host has no runner today: no strategy is active, and only the
zero-replica anchor exists. That is why it never showed. The first activated
strategy would have met it.

Tests (strategy-controller, 28 pass):
- `a_runner_on_a_superseded_config_map_is_rolled`, which fails with the
  drift check removed;
- `an_unknown_config_map_is_never_a_reason_to_roll`;
- `a_runner_names_the_config_map_it_is_given_and_the_secret_after_it`;
- `the_config_map_is_read_off_the_anchor`;
- `the_roll_patch_carries_the_config_map_when_given`.

Not order-path. The live proof needs an admin to activate a strategy
(`F-3`'s bot half needs that too). Until then the deploy shows the controller
reading the anchor without the WARN.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-35` | **A bot runner's `envFrom` named `trading-config`, a ConfigMap kustomize never creates.** strategy-controller built each runner Deployment at runtime with the literal name (`k8s.rs` `deployment_spec`). Base generates `trading-config-<hash>` and deliberately renames it on every config change (`deploy/k8s/base/kustomization.yaml`, "NO `disableNameSuffixHash`"). It rewrites references inside the manifests only, and a runner is created outside them. So a runner pod could not start (`CreateContainerConfigError`, the ConfigMap not found), or, where an unhashed one survived from before 2026-08-11, started on stale config (`KAFKA_BROKERS`, `CORE_API_URL`, the arming flags). `deploy/k3d/bootstrap.sh` still said the ConfigMap kept a stable name. | Activate a strategy on a host deployed by kustomize: its runner names a ConfigMap that does not exist. |

## `SB-1` — FIXED 2026-10-14 — a derived brief lineage could land on a scheduled-factory lineage

**Fixed** as the entry's first option: refuse a derived lineage that already
has versions no brief registered.

`briefs::db::lineage_holder` now knows whether the id was derived. A derived
id is refused when it has a registered version and no brief, in any status,
owns it. The refusal is 409 `lineage_collision`, with a message naming what
holds the lineage. A brief for the same instrument and objective derives the
same id, so it would be listed, and none can be missing.

The check does not use `strategy_brief_runs`: that links a run to its version
but can miss one (an unattachable version is only logged). Naming the strategy
id explicitly still continues such a lineage on purpose, as before.

Tests: `briefs_http_it::a_derived_lineage_held_by_versions_no_brief_registered_is_refused`
covers three cases:
- refused, with nothing stored;
- accepted when named;
- the named brief returned when asked again.

With the check removed it gets 201. All 15 briefs ITs pass.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `SB-1` | **A derived brief lineage can land on a scheduled-factory lineage.** Derived lineage ids are `<instrument>-<16-bit digest of the objective>` (`promotion::lineage`), the same scheme `factory_schedule.yaml` briefs use. `lineage_holder` refuses a brief whose lineage another BRIEF owns or whose newest spec trades another instrument, but a brief whose digest collides with a scheduled lineage on the same instrument would author the next version of that lineage. About 1 in 65,536 per scheduled brief on that instrument; the scheduled factory is off on every host today. Fix: refuse a derived lineage that already has versions no brief registered, or widen the digest for briefs. | A brief whose objective digests to a scheduled brief's on the same instrument. |

## `SB-2` — FIXED 2026-10-14 — a brief could ask for shorts the broker would not allow

**Fixed** as the entry proposed (S17 C10). When a brief asks for shorts,
which only an equity can, core-api's `create` reads the asset's `shortable`
flag. It uses the order path's paced client (`TradingClient::fetch_asset`),
behind its own `AssetCache` (`SUBMIT_SHORTABILITY_TTL_SECS`). If the broker
will not short the equity, the brief is made long-only with reason
`not_shortable`, before anything is spent. The migration-0025 CHECK and
`long_only_reason::NOT_SHORTABLE` had been waiting for this.

An unknown answer leaves the operator's choice as it was, with a WARN. That
covers no broker client (submission disarmed), a failed read, and no flag in
the answer. The pre-trade gate still refuses a short on such an asset.

`BriefCreated` gains `long_only` and `long_only_reason` (additive). The
brief form then says "Queued as …, long only: the broker will not short this
equity". The list's "long only" tooltip gives each reason in words.

Tests:
- `briefs::shortable` units: the side rule, and fixed or unchecked answers;
- `briefs_http_it::a_brief_asking_for_shorts_the_broker_will_not_allow_is_long_only`:
  SOXL becomes `not_shortable`, AAPL keeps `operator`. With the lookup
  removed it stays `operator`;
- the web-ui label test.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `SB-2` | **A brief can ask for shorts on an equity the broker will not short.** `long_only` defaults true and crypto forces it, but an operator who unticks it on SOXL (Alpaca `shortable: false`) can get a short spec that core-api's gate approves and the pre-trade gate then refuses on every live entry. The registry has no shortable field; equity shortability is per asset and can change at the broker. Fix (S17 C10, optional): read Alpaca's asset `shortable` at create (a paced core-api call) and force long only with reason `not_shortable`. | Untick Long only on a SOXL brief. |

## `F-21a` — FIXED 2026-10-14 (enforced in CI) — livebox could be armed with no gap statistics

**Fixed** by making the requirement a check, not a note.
`scripts/check_overlay_policy.py` renders every overlay. It fails one that sets
`SUBMIT_ENABLED=true` while its `gap-stats` CronJob renders suspended or absent.
Base suspends the job, and devbox enables it.

So livebox cannot be armed without enabling gap-stats in the same values file.
It also still needs its own data keys, and its first run before orders flow,
as the overlay header lists. That stays a promotion step; the CI check makes it
impossible to skip.

`local`, the operator's laptop, is exempt (`GAP_STATS_EXEMPT`). A nightly
1095-day SIP backfill is not wanted there, and its gate fails open as it
always has.

Tests: `test_check_overlay_policy.GapStatsRule` covers today's overlays, an
armed livebox without the job, and how the job's `suspend` is read. The real
render passes on all five overlays (`kubectl kustomize`, v1.31.4). With
livebox's `SUBMIT_ENABLED` flipped to `true`, it fails, naming F-21a.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-21a` | **livebox has no gap statistics, so promoting it as it stands would leave every equity unchecked.** Split from `F-21` (2026-10-14). The `gap-stats` CronJob is suspended in base and only the devbox overlay enables it. livebox holds no Alpaca data keys (`DATA_SOURCE=none`, and `live-readiness` asserts none are reachable), and nothing writes its `instrument_gap_stats`. Promoted as it stands, every equity's statistic reads `NoRow`. Bot entries are then allowed and counted (the gate fails open, `F-11`), and `/capabilities.risk_degraded` reports `gap_stats_stale`. Fix, at promotion: enable the CronJob in the livebox overlay with that host's own data keys, run it once, and check that every registry equity reads Known before arming orders. This is now in the overlay's list of what arming requires. | Promote livebox and read `GET /risk/overnight-gap/stats`: `summary.known` is 0. |

## `F-19` — FIXED 2026-10-14, checked on the paper host — a strategy whose id is `drift` could not be read by id

**Fixed** as the entry proposed: refuse reserved ids at register time.
`strategy_registry::http::RESERVED_STRATEGY_IDS` lists the static segments
routed directly under `/strategies/`. Today that is `drift` alone: web-ui's
pages are under `/factory/`, and the fleet route was put at `/strategy-fleet`
for this reason. `register` answers 422 `reserved_id: …` for a spec whose id
is one of them, and stores nothing.

Every insert into `strategies` goes through `register`. That covers the
factory and briefs (agent-runner's promote client) and a hand-sent spec. The
MCP server only reads. A derived lineage id
(`<instrument>-<digest>`) can never equal `drift`.

The router builds the drift route from the same constant. A unit test reads
the router's source and fails on any `/strategies/<literal>` route. A new
static segment must therefore be built from a reserved entry, or the build is
red. The test is whitespace-tolerant, because rustfmt wraps long routes.

Tests:
- `drift_is_reserved_and_ids_that_merely_contain_it_are_not`;
- `no_static_strategies_route_is_left_unreserved`, which fails on a literal
  `"/strategies/drift"` route;
- `strategy_registry_http_it::register_refuses_an_id_that_is_a_route_under_strategies`
  (Postgres): 422 and no row. With the refusal removed it gets 201, and the
  row exists.

Not order-path. On the paper host (`1a8501b`), a service-token register of
the example spec renamed `drift` was answered 422 `reserved_id`, and no
candidate was stored (`docs/verification/2026-10-14-f19-sb3-paper-host.md`).

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-19` | **A strategy whose id is `drift` cannot be read by id.** `GET /strategies/drift` is a static route registered before `/strategies/{id}` (`strategy_registry/http.rs` reads router), and spec ids are any `^[a-z0-9][a-z0-9-]{2,63}$`, so a strategy registered as `drift` is shadowed: bot-runtime's `registry_client` and the MCP server read `GET /strategies/{id}` and would get the drift list instead. Found by the gap #31 design check (2026-10-08), which put the new fleet route at `/strategy-fleet` to avoid adding a second shadow. Fix: refuse reserved ids at register time (or move drift out of the namespace with a compatibility alias). | Register a spec with `"id": "drift"`, then `GET /strategies/drift`. |

## `SB-3` — FIXED 2026-10-14, checked on the paper host — the brief worker and the idea committee shared their model ids

**Fixed** as the entry proposed: the model keys are scoped like the rest.
`llm::gate::build_with` builds the provider through the same reader that
resolved it, so a scoped worker reads `{scope}ANTHROPIC_MODEL_FRONTIER`
before `ANTHROPIC_MODEL_FRONTIER`. The same goes for the cheap model, the base
URL and the DeepSeek/Kimi equivalents (`IDEA_DEEPSEEK_MODEL_CHEAP`, …). The
scopes are `BRIEF_` and `IDEA_`.

With no scoped model key set, each worker reads the shared key exactly as
before. The devbox overlay sets none, so this host's models do not change.
Each worker's boot line ("… llm provider resolved") now names its frontier and
cheap model. A worker given its own models needs its own
`{scope}LLM_PRICE_*` to match; the overlay comment and both runbooks say so.

Tests: `a_scoped_consumer_reads_its_own_model_ids` (Anthropic, both scopes and
the shared consumer) and `a_scoped_openai_compatible_consumer_reads_its_own_model_ids`.
Both fail when `build_with` constructs from the unscoped environment, as it
used to. On the paper host (`1a8501b`), both workers' boot lines name
`claude-opus-5-5` / `claude-haiku-5-5`, unchanged, because no scoped model key
is set there (`docs/verification/2026-10-14-f19-sb3-paper-host.md`).

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `SB-3` | **The brief worker and the idea committee share their model ids.** `ANTHROPIC_MODEL_FRONTIER/CHEAP` are read unscoped by the Anthropic provider, so both workers on a host run the same two models; only provider, liveness, prices and token floors are scoped (`BRIEF_LLM_*`, `IDEA_LLM_*`). Fix: scope the model keys like the rest when a worker needs its own. | Try to run briefs on a different frontier model than the committee. |

## `F-23` — FIXED 2026-10-14, verified on paper — a partial fill that was then cancelled was left out of realized P&L

**Fixed** (`6201335`), as the entry proposed. `leaderboard::fetch_fills` reads every order that moved shares (`filled_qty > 0` with a fill price), whatever its final status, so a cancel-after-partial or an expiry-after-partial is in the FIFO book. Its time is when it filled, not when it was cancelled: a `FILLED` row's own `ts_ns` (its last event is its fill), any other row's newest `fill` / `partial_fill` event in `oms_order_events`, falling back to the row's time only when no fill event was recorded. The adjustments join uses the same time. That feeds the leaderboard (`W_PNL`), a strategy's per-version figures (gap #34) and the account P&L breakdown, which all read `fetch_fills`; the leaderboard ranking can move where such orders exist. What is still not countable is named instead: `/strategies/{id}/pnl` returns `filled_orders_not_counted` (an order with shares filled but no fill price or no side; it replaces `partial_fill_orders_not_counted`), and the strategy page says how many. Tests: `strategy_pnl_db_it::a_cancel_after_a_partial_fill_is_counted_at_its_fill_time`. A v1 buy of 0.5 at 100 partly fills at t=100 and is cancelled at t=300, around an untagged sell of 0.5 at 110 at t=200: v1 is credited +5. A second instrument with no fill event falls back to the row's time and still matches. A fill with no fill price is counted as uncountable. The test fails with the old `FILLED`-only filter, with the cancel time, and with no fallback. On paper (`docs/verification/2026-10-14-f23-cancel-after-partial.md`): a strategy-tagged buy of 5 AAPL filled 4 at 344.5 and was cancelled, then closed untagged at 344.44, and `/strategies/{id}/pnl` credited version 1 exactly the broker's −0.24.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-23` | **A partly filled order that is then cancelled or expires is left out of every realized figure.** `leaderboard::fetch_fills` reads `oms_orders` rows with `status = FILLED` only. A cancel-after-partial (`CANCELED` or `EXPIRED` with `filled_qty > 0`) moved shares at the broker that the FIFO book never sees. The damage is not limited to that order. The platform still trades the position those fills made (`submit::db::net_position` sums every status), so the matching open or close IS counted and FIFO-matches some other lot on the instrument. Later trades by any version or strategy there can be credited to the wrong opener, or to none, and a version can show no closed trades when it had some (S14 review, 2026-10-09). It feeds the leaderboard (`W_PNL`), a strategy's per-version figures (gap #34) and the account P&L breakdown (`account_pnl::fetch`). A naive fix (any status with `filled_qty > 0`) would misorder the book: `oms_orders.ts_ns` is overwritten by every event (`oms/state.rs`, `next.ts_ns = u.ts_event_ns`), so a cancelled row carries the cancel time, not its fill time. Until then `GET /strategies/{id}/pnl` counts such orders account-wide (`partial_fill_orders_not_counted`), and the strategy page says how many. Found by the S14 design check (2026-10-09). Fix: include them, ordered by the last fill event's time from `oms_order_events`. It moves the leaderboard ranking and needs a live cancel-after-partial on paper. Until then, `/pnl` could also name the instruments those orders are on, so a strategy page can say whether it is affected. | A limit order that fills in part and is then cancelled: the fill is in the broker's activities and absent from `/leaderboard`. |

## `F-34` — FIXED 2026-10-14, after-hours Close checked on paper — an extended close could be priced from an old quote, and its refusal left no record

**Fixed** (`9cd5c4b`), as the entry proposed, both halves.

**(1) The quote's age.** `extended_session_price` refuses a touch older than `CLOSE_EXTENDED_MAX_QUOTE_AGE_SECS` as `stale_quote`. The default is 300 seconds, clamped to 5..3,600, so no setting can switch it off or refuse every touch. What follows is what every unpriced reason already does:
- an operator's Close is refused with nothing touched;
- a service principal's queues a market order for the open;
- a converted extended entry stays a market order.

It is counted in `extended_limit_refused_total{reason="stale_quote"}`. The default is generous because a SIP quote's stamp is when the book last *changed*: an unchanged quote minutes old on a quiet after-hours book is still the book.

**(2) The record.** `close_unpriced` writes an `order_rejections` row under the caller's key, or a fresh one returned in the body. The row echoes the extended-hours limit close of the whole position it could not price, so the blotter's Rejected tab lists it; there is no `order_submissions` row, because nothing was submitted. A failed write is logged, and the refusal is still answered.

Tests:
- units for the bound and its clamp;
- `close_extended_it`: the captured SIP frame served days old refuses the close after one quote read and nothing else. The refusal is listed with its echo and message, and no submission row exists. The failed-read refusal is listed too.

Each test fails with its change removed.

**On paper, 2026-10-14** (`docs/verification/2026-10-14-f34-f31-after-hours-close.md`). The operator closed 1 AAPL at 16:37 ET. The current SIP touch was priced, not refused: a sell limit at 342.49 (the 343.00 bid less 15 bps), `extended_hours` true, filled at 343.00. No rejection row was written. The refusing half cannot be forced on AAPL's SIP quote, so `close_extended_it` stays its evidence.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-34` | **A close's extended-hours limit can be priced from a stale quote, and an operator's unpriced Close leaves no row, only a log line and a counter.** (1) `extended_touch` (`submit/http.rs`) takes `quote_cache::freshest(rest, cached)`, the later of the REST touch and the cache's, with no bound on its age, and nothing downstream bounds it either: a close is reduce-only, so `risk::validate` skips the freshness gate for it (`is_reduce_only_close`), and outside the regular session the gate is skipped for every order anyway (`ctx.market_open`). The REST read answers the last quote whenever it was made, so on a quiet after-hours book, or with a cache nothing is writing, the limit is priced 15 bps through a level the market may have left long ago: a sell rests unfilled once the bid has fallen below it, and once the bid has risen it is a looser limit than the 15 bps intended, free to sweep a thin book that much further down. The converted extended entry (`route_entry_to_extended_session`) reads the same touch. Pre-existing: the extended close priced from this touch before 2026-10-12. Fix: bound the touch's age in `extended_touch` (its own env, like `max_quote_age_ns`) and treat an older touch as `no_quote`, which refuses an operator's close and queues a service principal's as a market order for the open. (2) `close_unpriced` answers before `write_ahead`, so it writes no `order_submissions` or `order_rejections` row: it is a WARN line and `close_refused_total{reason}`, and the blotter's Rejected tab does not list it (its "Not listed" note says so, as does `submit/rejections.rs`). The operator reads the reason in the Close row when it happens; afterwards no stored record shows it was refused. Found by the review of `177f273` (2026-10-12). | (1) An extended-session Close, or a bot's extended exit or entry, while the freshest touch available is old: a thin after-hours book, or a stopped quote cache. (2) Any operator Close refused `close_unpriced`. |

## `F-27` — FIXED 2026-10-14, verified on paper — a limit order's gap verdict priced the whole position at its limit

**Fixed** (`2d686d7`), with the entry's first option. `gap_gate::price_position` splits the resulting position in two (`split_position`):
- the held shares the order keeps (adding keeps everything held, a reduction keeps what remains, a flip keeps nothing), valued at the market (`held_price`: the quote's higher side, else a current bar; never the limit, never raised to a stop);
- the order's own shares, valued at the order's price.

`overnight_gap::evaluate_exposure` judges that value. A market order is valued exactly as before. With no current market price, the held part falls back to the order's price and is still judged, counted as `overnight_gap_degraded{reason="held_priced_at_order_price"}`. The refusal and the logs name the held part's price ("priced at 50 (limit); the 105 held at 106.1 (quote)"). The gate now reads the quote for a limit order too, when shares are held.

Tests:
- units: the split, the entry's example (100 @ 106.1 + 10 @ 50 = 11,110, not 110 × 50), a far sell limit, a flip, the bar and unpriced fallbacks, and a stop;
- a proptest: the parts make up the result, and a market order is unchanged;
- `gap_gate_it`: 105 held plus a bot buy limit of 10 at 50 is refused (1,680.89 against 1,616.67), and is placed when the held part is valued at the limit (checked).

**Paper** (`docs/verification/2026-10-14-f27-held-shares-at-market.md`):
- before the fix, a bot buy limit of 311 SOXL at 55.69 beside 291 held (75% of the budget) was placed;
- after it, the same shape was refused 422, naming "the 292.571940806 held at 110.23 (quote)": 6,750.42 against 5,886.36.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-27` | **A limit order's gap verdict prices the whole resulting position at the order's limit.** *(The size cap's version of this for sells, a sell limit below the market sized at its limit, is fixed as `F-32`; a converted extended entry can no longer carry a stub-derived limit to the gate, `F-31`; the gate's limit preference itself is unchanged.)* `gap_gate::gap_price` prefers the limit (`F-11`'s rule, kept by `F-22`), and `overnight_gap::evaluate` multiplies the resulting net position by that one price, so shares already held are valued at the new order's limit, not the market. A buy limit far below the market under-states the risk of what is held (holding 100 SOXL at 106 and adding 10 at a limit of 50 is judged as 110 × 50); a sell limit far above it over-states it. bot-runtime sends market entries (`sink.rs`) and an extended-session conversion is limited near the touch, so the reach today is a service caller's deep limit beside a held position (the MCP server forwards orders with the service token); an operator's order is only warned. Found by the `F-22` design (2026-10-10). Fix: price the held part at the market (the gate's quote or bar) and only the order's own quantity at its limit, or take the larger of the two. | A service-principal buy limit far under the bid while SOXL is held: the worst case uses the limit for every share. |

## `F-25` — FIXED in code 2026-10-14 — live SIP bars were not Alpaca's bars

**First live comparison 2026-10-14 (`docs/verification/2026-10-14-f25-live-sip-bars.md`): not verified.** 92.7% of minutes equal Alpaca's exactly and `live_only` is 0, so the condition table holds; every differing minute logged is short of prints, which is `F-36`.

**Fixed**, all three parts, and the paper host's trade stream is SIP (`ALPACA_DATA_FEED=sip` in the devbox overlay).
1. **Sale conditions.** `Trade` carries Alpaca's conditions (`c`) and tape (`z`), additively (`market.proto` fields 9 and 10; stream and REST normalizers both fill them). `marketdata::eligibility` is Alpaca's own minute-bar table, read 2026-10-14 from its market-data FAQ ("How are bars aggregated?"): per condition and tape, whether a print may move the bar's prices and whether it adds to volume and trade count; several conditions take the strictest rule, an unlisted one restricts nothing. The aggregator applies it: an odd lot (`I`), average-price, out-of-sequence or derivatively priced print adds volume and moves no price; an official open or close (`Q`, `M`, `9`) adds nothing; a minute with no price-setting print, or no volume, has no bar. md_trades stores the conditions and both flags (migration 0005), and a correction re-derives a bar by the same rules (a NULL flag is a row from before 0005, read as eligible, so older bars re-derive as they were built). A correction's replacement keeps the original's conditions: `TradeCorrection` does not carry Alpaca's restated `cc` yet.
2. **Rolling deploys.** Each open bar remembers the `(exchange, seq)` of every identified print it folded and refuses a repeat (`AggError::Duplicate`, counted as `consolidator_trades_duplicate_total`); `seq` 0 means no id and is never deduped. A minute closed without a bar releases the restart checkpoint like an emitted one.
3. **`backfill --resume`** anchors on backfill-written rows (`emitted_trade_count IS NULL`), so live SIP bars under the same source cannot hide a missed night.

Also: the feeds panel words a stored but unarmed group (the retired IEX rows after the switch) as "not armed in this deployment", never "stalled". The golden replay's expected bars were regenerated from the unchanged capture: 109 of its 289 prints are odd lots, and four bars' prices moved. Tests: the eligibility table row by row plus Alpaca's worked example and a proptest (adding a condition never widens); aggregator units (eligibility, no-bar minutes, duplicates, a minute's first print deduped); checkpoint; trade rows; `corrections_it` (re-derivation by the rules, the backing count, a bar left with volume-only prints dropped), each failing with its filter removed; backfill's resume query against Postgres, failing without the new predicate. Live comparison on the paper host: PLAN's `F-25` block.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-25` | **Live SIP bars are not Alpaca's bars, which blocks moving the paper host's trade stream to SIP.** Found by the S18b deploy review (2026-10-09); the operator chose "quotes only for now". Three parts. (1) Sale conditions: the normalizer drops Alpaca's trade conditions (`AlpacaTrade` has no `c`; `crates/marketdata/src/alpaca.rs`), and `Aggregator::observe` (`crates/marketdata/src/bars.rs`) folds every print. SIP carries off-exchange and late prints that Alpaca's own minute bars exclude (average price W/B, derivatively priced 4, prior reference P, out of sequence Z/U, contingent 7/V, official open/close Q/M, odd lot I). Live-built bars are written first, and the nightly `backfill --resume` cannot replace them (`ON CONFLICT DO NOTHING`, same source 1), so gap-stats would read them instead of Alpaca's REST bars, and a 15:59 bar closing on an ineligible print moves that session's close. The local stack has streamed SIP this way since 2026-09-30. (2) Rolling deploys: feed-handlers' default RollingUpdate runs two pods for a few seconds, both produce the same prints, and the aggregator has no dedup, so that minute's bar double-counts volume and trade_count and its correction is skipped for good (`emitted_trade_count` above stored prints). (3) `backfill --resume` starts a day before the newest stored source-1 minute; with a live SIP writer under the same source, a night the job missed is never fetched, and gap-stats pairs the sessions either side of it as one "overnight" gap. Also: the market-data feeds panel words the retired IEX rows "stalled" for 4 days after a switch. Fix: carry conditions into `Trade` (additive) and apply the eligibility table in the aggregator; dedupe per open bar on (source, seq), or `strategy: Recreate` for feed-handlers; anchor `--resume` on backfill-written rows (`emitted_trade_count IS NULL`); neutral wording for stored-but-unexpected groups. Then set `ALPACA_DATA_FEED=sip` on devbox (the deploy probe and `check-trade-stream.sh` are ready). | Setting `ALPACA_DATA_FEED=sip` on the paper host today. |

## `F-15` — FIXED 2026-10-14, checked on the paper host — `DATA_SOURCE` was set everywhere and read by nothing

**Fixed** (slices 1 and 2 of the design; slice 3, capture distribution, stays open in the design doc). feed-handlers reads `DATA_SOURCE` once at boot (`config::DataSource`). Unset or anything but `live`, `live_paper`, `replay`, `golden_replay`, `none` stops the service. Under a label that is not live it opens no **Alpaca** market-data socket, whatever flags or credentials are present: the equities stream (and its REST backfill) and `ALPACA_CRYPTO_ENABLED`'s crypto trades are recorded on `/feeds` as disarmed with reason `data_source`, and the Feeds page says why. Two things are deliberately not gated. The broker order-update stream is the order path, not market data. The public crypto venues hold no Alpaca slot, and the design leaves them to `CRYPTO_VENUES`. An Alpaca `406 connection limit exceeded` is now an ERROR naming this entry and counted (`feed_connection_limit_refused_total`) instead of one more reconnect warning. CI (`scripts/check_overlay_policy.py`, unit-tested by `scripts/test_check_overlay_policy.py`): every overlay has a valid label, each live label is held by one overlay at most, and a `none` overlay sets no `CRYPTO_VENUES`.

**Checked on the paper host** (`docs/verification/2026-10-14-f15-data-source.md`): under `live_paper` the equity stream is armed on SIP and subscribed, nothing is disarmed by `DATA_SOURCE`, and no 406 was counted. The refusing half is proven offline: no running environment carries a non-live label with credentials.

**What changes for `local`.** It declares `replay`, so it no longer holds a live SIP socket: the account's live slot is `devbox`'s (`live_paper`), per the operator's 2026-09-30 decision. Its broker stream and public crypto venues still connect. Nothing replays into it yet; that is slice 3.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-15` | **An Alpaca account gets 2 concurrent market-data connections** (measured 2026-09-30: a third gets `406 connection limit exceeded`). `feed-handlers` is deployed in all five overlays, and PR #170 spent the second slot by moving `local` to SIP, so `local` + `devbox` now hold both. A third live environment does not fail loudly — Alpaca refuses the NEWCOMER and leaves the incumbent untouched, so the only symptom is a feed that is silently empty. Compounding it: `DATA_SOURCE` is set in every overlay and **nothing in Rust reads it**, so `local` declares `replay` while holding a live SIP socket. Design, with the decision and the rejected alternatives: `docs/superpowers/specs/2026-09-30-one-vendor-connection-per-account-design.md`. | Arm a vendor socket in a third environment, or read `DATA_SOURCE` and believe it. |

## `F-33` — FIXED 2026-10-14, verified on paper — a stub-sided quote closed a protected position at market

**Fixed** (`dbc0f25`), as the entry proposed. `plan::ThroughBand` gains `max_spread_bps` (`PROTECTIVE_MAX_SPREAD_BPS`, default 500, clamped to 1–2,000 by `F-31`'s `close::clamp_max_spread`, so no setting can switch it off). `stop_marketability` returns `Unchecked(WideQuote)` for a touch wider than that (`close::touch_spread_bps`): the stop is placed as for a missing or stale quote and counted (`protective_stop_marketability_unchecked_total{reason="wide_quote"}`). Its own setting rather than `CLOSE_EXTENDED_MAX_SPREAD_BPS`: the two bounds guard different actions. Tests: units on the captured IEX stub frame and its short mirror, a wide real book judged up to and including 500 bps and not past it, the band proptest requiring a too-wide touch to be `WideQuote`; `protect_sweep_it` (the stub in the regular session places a stop for a long and a short instead of a market close; without the bound it sends the close). **Verified on paper** (`docs/verification/2026-10-14-f33-stub-quote-protective-close.md`): a stub cannot be produced on the SIP feed, so the run proves real books are still judged — a post-fill stop under the bid placed as a stop with nothing unchecked, and one over the ask judged through and closed by the protective path, as before.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-33` | **A stub side makes a protective stop read as through the market, and the sweep closes the position at market.** `protect::plan::stop_marketability` (`submit/protect/plan.rs`) asks only that both sides be positive, uncrossed and fresh; the through band it then applies is `max(PROTECTIVE_THROUGH_BAND_SPREAD_MULT × (ask − bid), pct × reference)`, and a stub widens the spread term with it. On the captured IEX frame (`0.01` / `335.99`) a long's sell stop at 330 reads as through by 329.99 against a band of 3 × 335.98 = 1,007.94, so it is within the band; `through_action` returns `Close` for an equity in the regular session, and the sweep sends a market close in place of the stop. A short's buy stop under a stub ask is the mirror. Out of the regular session an equity is deferred, so nothing is sent. The spread multiplier exists to tolerate a wide but real book; nothing bounds how wide a book may be and still count as one, the hole `F-31` closed for extended limits. Reached only when the sweep's touch (REST or the quote cache, `quote_cache::freshest`) is an IEX read with a stub side during the regular session (see `F-30` for when an IEX read happens); devbox pins SIP. Found by the `F-31` review (2026-10-12). Fix: treat a touch wider than a bound (`F-31`'s `touch_spread_bps`, its own env) as `Unchecked(UnusableQuote)`, so the stop is placed as before and the gap is counted, rather than closing on it. | A long protected by a sell stop near the market while the sweep's equity quote is an IEX read with a `0.01` bid, in regular hours. |

## `F-28` — FIXED 2026-10-14, verified on paper — a reducing order was refused by the gap gate

**Fixed** (`8652eb7`). Policy taken: allow, and count, an order that REDUCES the position. `submit::gap_gate::reduces` says whether it does: the position ends smaller, on the same side or flat. A flip is not a reduction, even to a smaller position: it opens the other side, priced on the other tail, and stays judged like any entry; nor is an order from flat. The verdict carries it, computed from the ledger position the gate already reads. `place` allows a reducing `Breach` from every principal, logs a WARN, and counts `overnight_gap_breach_allowed_total{reason="reduces_position"}`; a non-reducing breach is refused or warned exactly as before. The verdict itself is unchanged: it is about the remainder, which can still breach. Tests: units and a proptest for `reduces`; `gap_gate_it` (an over-budget long of 150: a bot's trim placed and counted, a buy of 1 and a flip to a 140 short refused, the operator's trim counted), each failing with its guard removed. **Verified on paper** (`docs/verification/2026-10-14-f28-reducing-orders.md`): with 404.67 SOXL over budget on `dba74bd`, a service market sell of 5 got 422; on `8652eb7`, with 405.12 over budget, the same sell was placed and filled, counted and warned, while a buy of 1 was still refused. Noted there: the refusal text names the order's quantity beside the resulting position's risk.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-28` | **A reducing order can breach the gap budget, and a service caller's is refused.** `overnight_gap::evaluate` judges the position the order leaves behind, so a sell that trims an over-budget long to a smaller over-budget long is a `Breach`, and `place` refuses it from a service principal (or no principal) like an entry. Its doc said "a reducing order can never breach" until `F-22` corrected the doc; the behaviour is unchanged, but since `F-22` a MARKET reduce is priced (it used to read Unknown and pass), so it now meets the refusal too. bot-runtime's exits go through `POST /positions/{id}/close`, which the gate does not run on; the reach is a partial reduce through `POST /orders` with the service token, which the MCP server forwards verbatim. Refusing a reduction keeps the larger position, so this is a policy question, not only a defect. Found by the `F-22` design (2026-10-10). Fix: allow, and count, an order whose resulting position is no larger in magnitude than the current one; or decide to keep refusing and say so here. | A service-principal market SELL of part of an over-budget SOXL long through `POST /orders`: 422 `overnight_gap_exceeds_daily_kill`. |

## `F-24` — FIXED 2026-10-14, verified on the paper host — raw market data was never deleted

**Fixed** (`services/consolidator/src/retention.rs`): the consolidator applies a TimescaleDB retention policy to the RAW hypertables on every start, from `MD_RETENTION_TRADES_DAYS`, `MD_RETENTION_QUOTES_DAYS` and `MD_RETENTION_CRYPTO_MID_DAYS` (base ConfigMap: 30 each; `0` or unset keeps everything; a week or less is refused, because a correction or a Kafka replay must still find the original prints). It is idempotent (a matching policy is left alone, so a restart does not churn the job) and runs in its own task after the migrations, so a failure is retried without holding up ingest. **`md_bars_1m` has no retention and no knob:** the promotion gate, the agent-runner factory and brief worker, gap-stats and the backfill's `--resume` check all read 1095 days of bars, and a shorter retention would have the nightly backfill re-fetch three years only for retention to drop them again. The deploy now refuses to land on the paper host with under 5 GB free on `/` (warns under 15), and `devbox-diagnostics` prints each hypertable's size and its retention and compression jobs. This reverses the timescale-writer design's "no retention" line (`docs/superpowers/specs/2026-07-08-timescale-writer-design.md`), which deferred it until disk pressure appeared. Tests: units for the setting and its floor; `tests/retention_it.rs` in a throwaway TimescaleDB 2.17.2 database (a 60-day-old trade is dropped and a recent one kept, a 60-day-old bar kept; re-applying does not churn the job; a new interval replaces it; `0` removes it; a refused value changes nothing), each failing with its guard removed. **Verified on the paper host 2026-10-14** (`docs/verification/2026-10-14-f24-retention.md`): the consolidator logged the three policies at 30 days on its first start, Timescale lists three retention jobs, each already run successfully, and none on `md_bars_1m`; the baseline is bars 382 MB, trades 82 MB, quotes and crypto mids empty (no crypto venue is armed there), with 27G free on `/`. Market data is not what is filling this disk today; the retention matters once SIP streams into `md_trades` (`F-25`).

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-24` | **Market data is never deleted, and a SIP stream would multiply how fast it grows.** The consolidator's hypertables (`md_trades`, `md_quotes`, `md_bars_1m`, `md_crypto_mid`) have a compression policy after 7 days and no retention policy anywhere (`services/consolidator/migrations/0001_market_hypertables.sql`; no `add_retention_policy` or `drop_chunks` in services/, crates/ or tools/). The paper host streams IEX, which grows slowly. A SIP stream (every exchange's prints, 04:00-20:00 ET; see `F-25`) would grow it by roughly 0.4-3.3 GiB a day before compression, by in-repo measurements (low confidence; regular hours never measured). The paper host is also the CI runner and keeps the cargo cache on the same disk, which had 34 GB free on 2026-10-09 (devbox-diagnostics, `df`). Nothing alerts on free space there; only the live host's job checks it. Fix: a retention policy on `md_trades` (bars are what bots, gap-stats and the strip read; raw trades older than the backfill and correction windows have no reader), plus a free-disk check in `devbox-diagnostics` or the deploy. Needed before the paper host streams SIP. | The paper host's disk filling over weeks of SIP; Postgres then stops accepting writes, which stops the order path's ledger too. |

## `F-31` — FIXED in code 2026-10-12, normal book checked on paper 2026-10-14 — an extended-hours limit was priced from a stub touch

**Fixed** (`submit::close::extended_close_limit_px`): a touch wider than `CLOSE_EXTENDED_MAX_SPREAD_BPS` (default 500, clamped to 1..2,000; the ceiling stays far under the stub's 9,999.7 so no setting can switch the bound off) of its higher side is not a usable touch, so no extended-hours limit is derived from it. The captured IEX frame (`0.01` / `335.99`) is about 10,000 bps wide and now prices nothing on either side, as does a stub ask or a crossed stub; real out-of-hours books on what this platform trades are a few to tens of bps wide. Both callers handle "no usable touch" without a stub-derived price: the Close route now refuses an operator's close, `422 close_unpriced` with nothing touched (operator choice 2026-10-12, PLAN "No unannounced market close"; it used to queue a market order for the next open), while a service principal's close still queues that market order, because bot-runtime does not retry a refused exit (a halt sends one exit per symbol, and the interpreter stops tracking a position it has exited), and an extended entry is left a market order, which `#90` refuses (`market_closed_for_entry`) when it carries a protective stop, as every bot-runtime entry does; a plain service market order without one queues for the next open like any out-of-hours market order. A touch so close to zero that the price rounds to 0.00 also prices nothing (it is rounded before the positivity check). So nothing reaches the broker at a stub-derived price, and the gap gate never sees one (its general limit preference is `F-27`). A refusal for width is logged at WARN with the touch and counted as `extended_limit_refused_total{reason="spread"}`. Tests: units and a proptest in `close.rs` (a price only from a touch within the bound, through the touch on the right side) and `market_data_golden` (the IEX frame prices nothing, the SIP frame prices 335.52 / 336.59), each failing with the bound removed, plus the ceiling refusing the stub at the highest setting. **Paper, 2026-10-14** (`docs/verification/2026-10-14-f34-f31-after-hours-close.md`): an operator's after-hours Close of 1 AAPL on a 6-bps SIP book went out as a limit 15 bps through the bid and filled, so normal books are unaffected. The stub itself cannot be forced on the SIP tape; the IEX golden frame covers it.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-31` | **An extended-hours limit built from a quote with a stub side is sent at the stub.** `submit::close::extended_close_limit_px` prices an extended-session limit at `bid × (1 − 15 bps)` for a sell and `ask × (1 + 15 bps)` for a buy, and only asks that both sides be above zero. On the captured IEX frame (`0.01` bid, `335.99` ask) a sell gets a limit of about 0.01. Two paths use it: `route_entry_to_extended_session` converts an extended spec's market entry to that limit, and the size cap then judges it at the limit (the limit wins, `F-30` does not reach it), so a converted short-open is checked at 0.01 a share; and an extended-hours close is sent at that limit, which is reduce-only and uncapped but is in effect a market order into a thin book. The `F-22` overnight-gap gate prefers the limit too (`gap_gate::gap_price`), so a converted short-open's gap check is also judged at 0.01: both money gates were bypassed, not only the size cap. **Size-cap half closed by `F-32` (2026-10-11)**, whenever the size check's own quote read is two-sided: a sell's limit is now raised to the two-sided quote's higher side, so the converted entry above is sized at 335.99. Still open: the gap gate's half, and the order itself, which is still sent at the stub-derived limit. Reached only by an extended-hours spec or close on an equity quote read on IEX (see `F-30` for when that happens); devbox pins SIP. Found by the `F-30` design (2026-10-11). Fix needs a policy: refuse a quote whose spread exceeds a bound for these limits (fall back to the existing no-quote path), or price from the other side less a bound. | An extended spec's sell entry, or an extended close, on an IEX-read quote with a stub bid. |

## `F-32` — FIXED in code 2026-10-11 — a sell limit below the market was sized at its limit

**Fixed** (`risk::validate::reference_price`): a sell's limit is raised to the two-sided quote's higher side, `max(limit, max(bid, ask))`. A limit bounds what a buy pays, so buys keep their limit; a sell limit below the market fills at or above its limit, up to the market. A sell limit above the market is unchanged (the limit is the higher), and with no two-sided quote the limit stands alone as before, because refusing there would refuse every resting sell limit whenever the quote read fails. The same review found a pre-existing sibling, fixed with it: a stray `limit_price` on a `market` or `stop` order (not refused upstream, and forwarded to the broker) was taken as the price, so a market buy carrying `limit_price: 0.01` was sized at 0.01. Only a `limit` or `stop_limit` order's limit is a price now.

What changes outcome: a sell limit or sell stop-limit (or `opg`/`cls` auction limit, which `marketability` also skips) below the quote's higher side whose `qty × market` is over the cap; a stop-limit sell is judged at the market even before its trigger, which is conservative. That includes reducing sells sent through `POST /orders`, such as an operator's protective sell stop-limit on a long; the Close button and flatten skip the size cap. A stub ask can make a sell limit above the real market read as over the cap: that fails closed, as `F-30` does for a market order on the same quote. It closes the size-cap half of `F-31` whenever the size check's own quote read is two-sided (the conversion and the check read the quote separately; if the second read is not two-sided, the limit stands). The gap gate still prefers the limit (`F-27`).

Tests in `validate.rs`: the raise (a sell limit below the market, a deep sell limit after the close) and the stray limit price each fail with their fix removed; two more guard the raise's reach (a buy limit, and a sell limit with no two-sided quote, keep their limit); a proptest draws independent stop prices and quotes with a zero side. `market_data_golden`: a sell limit of 100 AAPL at 0.01 on the captured IEX frame, refused at 335.99. **Verified on paper 2026-10-12** (`docs/verification/2026-10-12-f30-size-cap-higher-side.md`): a sell stop-limit of 100 at a 1.00 limit was refused at "(100 at 340.04)".

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-32` | **A sell limit far below the market is sized at its limit while the market is closed.** `reference_price` prefers the limit, and a limit is the right bound for a buy (it pays at most its limit) but not for a sell: a sell limit below the market fills at or above the limit, up to the market. During the session `marketability` refuses such a plain limit as `marketable`; when the market is closed it is skipped (LESSONS §2), so a short-open sell of 1,000,000 AAPL at a limit of 0.01 is estimated at 10,000 and passes the 25,000 cap, then trades at the open. The `F-22` gap gate prices it at the limit too (`F-27`). Reached by a human or a service caller that types such a limit; bots send market orders. Found by the `F-30` review (2026-10-11). Fix: size a sell at `max(limit, the two-sided quote's higher side)` when a quote exists, which leaves a sell limit above the market at its limit. | A sell limit at 0.01 for a large quantity, sent after the close. |

## `F-30` — FIXED in code 2026-10-11 — the size cap priced a market order at the quote mid

**Fixed** (`risk::validate::reference_price`): the limit price; else, for a two-sided quote (both sides above zero), its higher side `max(bid, ask)`, raised to the stop price for a `stop` order; else the stop price; else no price, so `UnpricedSize` fails closed. A one-sided quote is no price, because its only side may itself be the stub: a `0.01` bid with no ask priced a buy of a million shares at 10,000 (found by the review of the first cut, which accepted one-sided quotes). Two more fail-opens in the same function went with it: a quote with both sides zero estimated 0 and passed as enforced, and a plain `stop` order was priced at the mid with its stop ignored. The `exceeds_notional` message now names the quantity and price it judged (`estimated notional 33599.00 (100 at 335.99) exceeds max 25000`).

What changes outcome: on a two-sided quote, an order within half a spread of the cap (the mid moved to the higher side); a buy `stop` above the market, now judged at its stop; and a market or stop-less order on a quote that is not two-sided, now refused as `UnpricedSize`, because `SUBMIT_MAX_QTY` is unset in every overlay. That last includes a ticket market sell sent through `POST /orders`; the Close button and flatten skip the size cap and are unaffected, as are limit and notional orders. Nothing in the repo sizes orders up to `max_notional` today: bot-runtime sizes from the bar close at no more than 25% of equity (the schema's cap), which reaches the 25,000 default only at about $100k of equity (the paper account holds about $32k); DCA and the ticket's dollar mode send a notional; idea loads are limits.

Tests: units and a proptest in `validate.rs` (the proptest draws zero sides 1 in 8 and checks both branches), each failing with the mid restored, and the not-two-sided test also failing with one-sided quotes accepted; `market_data_golden::the_size_cap_judges_each_frame_at_its_higher_side` on the captured IEX and SIP frames. **Verified on paper 2026-10-12** (`docs/verification/2026-10-12-f30-size-cap-higher-side.md`): a market buy of 80 AAPL was refused at "(80 at 340.04)", the ask. Adjacent holes filed as `F-31` and `F-32`.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-30` | **The risk engine sizes a market order at the quote's midpoint, so a quote with a stub side halves the notional it checks.** `risk::validate::reference_price` estimates an order with no limit at `(bid + ask) / 2`, and `size_limits` checks `max_notional` against that estimate. Nothing asks whether the quote is a market: any positive bid and ask pass. The deploy probe captured one that is not (2026-10-10, `fixtures/alpaca_latest_quote_aapl_iex.json`): IEX's own AAPL book after the close, a `0.01` bid on IEX against a `335.99` ask. Its mid is 168.00, so a market buy is checked at half its price and passes `max_notional` up to twice the cap. The `F-22` gap gate is not affected: it prices at the higher side. Not reached on the paper host today: `ALPACA_QUOTE_FEED=sip` there, and the account default also answers SIP (the probe's default and `sip` bodies are byte-identical). It is reached by any equity quote read on IEX. The likeliest way: `ALPACA_QUOTE_FEED` is unset on an account without a SIP subscription, whose default tape is IEX (Alpaca's market-data FAQ). Only the devbox overlay sets the pin; `livebox`, `prod`, `local` and `ci` leave it unset. Two other ways: `ALPACA_QUOTE_FEED=iex`, or the account default after a refused SIP pin. Thin SIP books can be wide too, which is unmeasured. Found by the probe-frame golden test (2026-10-10). Fix: estimate a market order at the higher side, `max(bid, ask)`, like the gate, for buys and sells alike. Pricing an order at the side it takes would make sells far worse: this frame's sell, a short-open included, would be checked at the 0.01 bid, about 33,600 times under. Also consider treating a quote whose spread exceeds a bound as no quote, so `UnpricedSize` fails closed. It is a risk-engine change, so it needs a proptest and a paper run. | A market buy of AAPL sized at about 1.9 × `max_notional` / ask, with the equity quote read from IEX after the close. |

## `F-20` — FIXED 2026-10-10, verified on paper 2026-10-14 — a still-filling bracket's stop leg read as protection

**Verified on paper 2026-10-14**
(`docs/verification/2026-10-14-f20-dormant-bracket-legs.md`): beside a 2-share
long with no stop and a resting bracket buy of 2 whose stop leg was `held`,
the sweep logged the dormant-leg WARN (`active_qty` 0, `dormant_qty` 2),
re-armed the long's stop for 2, and moved
`protective_stop_dormant_leg_discounted_total` 0 -> 1; `GET
/positions/protection` read `covered_qty` 0, then 2, never 4. A filled
bracket's `held` stop counted as protection (`broker_holds`). The captured
frames (`tests/fixtures/alpaca_orders_f20_*.json`, read by
`tests/f20_frames_golden.rs`) settle what the entry below left open: an OTO
is `order_class` `oto` on parent and leg, and every group shares
`created_at`. They also carry a `group_id`/`group_role` per member, new since
the July capture and unread by core-api: a sturdier pairing key, should
`created_at` ever disagree within one read (it never has).

**What was wrong.** Alpaca keeps a bracket or OTO entry's legs inactive until
the parent fills completely, and the `status=all` list the sweep reads carries
parents and legs as unlinked top-level orders. `plan::live_stops` counted every
live stop-shaped order on the reducing side, so a resting entry's full-size
stop leg read as covering the position: a settled row on the same symbol read
`BrokerHolds` and was not re-armed, or was re-armed undersized. The display
route (gap #1) already discounted dormant legs; the sweep did not.

**One coverage definition, shared** (`plan::coverage`). Live reducing stops
split into `active` and `dormant`, plus `pending_fill` (what a still-filling
entry has already filled) and `unpaired_parents`. `covered_qty` returns the
active quantity, which carries the fix into `protection_state`,
`uncovered_qty` and `sweep_verdict` with no signature change, and
`protection_view::classify` uses the same function (its own
`dormant_leg_qty` is gone).
- **Pairing.** Advanced orders (`order_class` `bracket`, `oto`, `otoco`) are
  grouped by `created_at`: all four captured bracket groups in
  `tests/fixtures/alpaca_orders.json` share one byte-identical value across
  parent and legs. In a group with members on both sides, a live entry-side
  parent makes every live reducing stop-shaped leg dormant, **whatever the
  leg's own status**: Alpaca reads `held` both before and after a fill, and no
  OTO frame has been captured. A filled or cancelled parent leaves its legs
  active.
- **Fallback.** Any other advanced order (no readable `created_at`, no mate on
  the other side) keeps the display route's earlier bound: the held stop legs,
  at most the live parents' quantity. The sweep warns and counts
  `protective_stop_multileg_unpaired_total` when it applies.
- **Arming.** The sweep arms `min(fill, qty_available, armable_qty)`, where
  `armable_qty` is the uncovered quantity less `pending_fill`: the parent's
  legs activate for its full quantity on completion, so arming those shares
  too would leave more stop than position. A row held back only by that logs
  "the rest is a still-filling bracket entry's" (the residual is `F-26`).
  Protection is judged on active coverage only: a pending fill never reads as
  protected.

**By-id stops are credited, across read epochs; a short arms only on stops it
can see.** A recorded stop missing from the symbol's page is looked up by id
(`TradingClient::order_by_id`, the same single paced GET, now keeping the
body), at most once per pass. A live recorded stop is coverage for EVERY row
on its side, not only its owner's: judged without it, a SHORT row on a busy
symbol armed beside it, past the position (a buy stop reserves no shares, so
`qty_available` never stopped it). On a LONG, `qty_available` caps that arm:
a resting sell stop reserves its shares. `sweep_instrument` therefore:
- appends a stop found live to the epoch's read, so the rows after it in that
  epoch count it;
- carries into each NEW epoch's read every recorded stop of the group the
  pass has seen live: found by id, or listed live on an earlier epoch's page
  (`begin_epoch`, no paced call). The re-read page can miss either: the first
  is off it already, and the second falls off when newer orders push it past
  the newest 500. Before this a row judged after an epoch boundary armed
  beside them: on paper each lookup is a ~300ms paced call against a 500ms
  budget, so a busy symbol's lookups span epochs. The merge is by id
  (`plan::with_found_live`): a stop the new page lists is taken from the page
  and never counted twice;
- on a SHORT, before a row without a live stop of its own is decided (the
  only kind that can arm), looks up every remaining row's off-page stop
  (`next_lookup`). Before this the newest row, which runs first (#162), was
  judged before an older superseded row's lookup had found that row's stop;
- on a SHORT, refuses to arm while any other settled row on its side has a
  recorded stop the pass could not resolve: its by-id lookup failed (a 5xx,
  a 429, a timeout), whether that row was decided before or is still to run,
  or (defensively) a remaining row's stop is neither listed nor looked up
  (`unresolved_stop`). That stop may be live. The row is a loud `Failed`
  (WARN, `protective_stop_failures_total`), keeps wanting a stop, and the next
  pass looks again;
- on a LONG, looks up only a row's own recorded stop, as before `F-20`.
  Resolving the others' first would only delay a new fill's stop, and under
  lock contention past the pass: a Close taking the lock between epochs ends
  the group before the new fill is reached;
- decides a row whose own stop is live without checking the budget first: the
  decision makes no broker call (`BrokerHolds`, or a ledger-only retirement),
  so ending the epoch there would only pay another read pair.

So, within the rows of one pass's window: a short row never arms beside a
recorded stop of the group the pass has seen live (listed on any of its pages,
or found by id), and arms nothing while another row's recorded stop on its
side is known only by a by-id lookup that failed this pass; a long row arms
at most `qty_available`, as before. Live stops nobody recorded, and recorded stops of rows outside the
window, are judged from the page alone.

Each lookup is a step of its own, checked against `SWEEP_LOCK_EPOCH_MS` before
it starts exactly as a row's decision is, so the panic-wait arithmetic in
`DEFAULT_SWEEP_LOCK_EPOCH_MS` holds (about 2000ms of the 3000ms wait at worst;
before, a row's own lookup ran inside the row, 2300ms). The one decision taken
without that check makes no broker call. No id is looked up twice in a pass,
and every id looked up is a recorded stop of the group that the read missed.
A carried stop may have died since it was seen: at worst a row under-arms for
one pass, and the next pass's read and lookups correct it.

`report_uncovered` judges the final epoch's read, which by then holds every
stop carried or found live, so it credits them with no paced call of its own.
It labels its counter `reason=entry_still_filling|no_row_can_arm`, its WARN
carrying `dormant_qty` and `pending_fill`. A discount that turns Protected
into Unprotected warns and counts
`protective_stop_dormant_leg_discounted_total`.

**Unchanged:** the `status=all` read (no `nested`), the verdict order,
`protect_filled`, close, panic, flatten-all, the extended-hours expiry and
reclaim, crypto (it never carries an advanced `order_class`), and a wash-trade
refusal of a re-armed stop stays a loud `Failed`.

**Tests.** `plan.rs` units on the captured groups re-keyed in status, quantity,
fill and symbol (the short cases mirror side and position intent: no short
bracket has been captured) and a proptest, 1024 cases (active + dormant is
every live stop; dormant within the live parents; whenever anything is
armable, active + armable + dormant <= |pos| + Σ(parent qty - parent filled),
i.e. no more stop than position once the live parents complete;
order-independent). That bound fails if either `pending_fill` accumulation in
`plan::coverage` (paired or unpaired) is dropped; the bound it replaced held
for any `pending_fill` and could not.
`protect_sweep_it`: a resting bracket no longer masks a dead recorded stop, a
filled bracket's held leg still holds, the manual-reduce partial arms 1 not 2
(long and short), a wash-trade 403 is `Failed`; the #162 proptest gains a
resting or partial group. Each was checked to fail on the behaviour it guards
against.

The by-id credit, by mechanism, each test checked to fail with only that
mechanism removed:
- **in-epoch append:** `a_short_does_not_over_arm_beside_a_stop_found_off_the_page`
  and `a_short_row_judged_before_the_owner_of_an_off_page_stop_does_not_over_arm`;
- **resolved before a short row may arm:**
  `a_short_row_judged_before_the_owner_of_an_off_page_stop_does_not_over_arm`
  (short -2, the older superseded row owns the off-page live stop, the newest
  row has none or one found dead). Without the lookups it no longer
  over-arms: the defensive half of `unresolved_stop` fails the stopless row
  instead, and the test fails on that `Failed`;
- **stops found by id, carried across epochs:**
  `a_short_does_not_over_arm_after_an_epoch_boundary_beside_off_page_stops`
  (short -3 from four 1-share sells, three off-page live stops, the stopless
  row judged on a re-read), `an_off_page_recorded_stop_is_credited_by_the_uncovered_report`
  (two stops found in different epochs, the report judging the second read;
  with a half-size control that IS reported), and the 30-stop
  `a_bounded_emergency_waiter_gets_the_lock_during_a_long_slow_group`, which
  asserts nothing uncovered;
- **stops listed on an earlier page, carried across epochs:**
  `a_short_does_not_over_arm_after_a_listed_stop_falls_off_the_page` (short -2
  from three 1-share sells; the newest row's stop is listed on the first page
  only, the stopless row is judged on a re-read; no placement, no lookup of
  the carried stop). Its control keeps the stop on the page at short -3: the
  stopless row arms exactly 1, and fails if a stop both listed and carried is
  counted twice;
- **a failed lookup on a short:**
  `a_short_row_does_not_arm_while_another_row_s_stop_lookup_fails` (short -2;
  the owner of a live off-page buy stop for 2, whose lookup answers 500, runs
  after the stopless row, then before it: no placement, both rows `Failed`,
  one lookup). Its long control (3 shares, 1 available) still arms the 1;
- **a long row looks up only its own stop:**
  `a_long_s_new_fill_arms_on_the_first_read_beside_older_off_page_stops`
  (20 older rows' live stops off the page, 150ms per call, a Close contending
  1s in: the new fill's stop is the third broker call, inside the first
  epoch, ahead of the Close);
- **no budget check before a decision that makes no broker call** (a row
  whose own stop is live, or whose own lookup failed):
  `a_covered_group_s_lookups_cost_no_extra_read_pair` (four rows, long and
  short, each with a live stop off the page, 300ms per call: 2 read pairs and
  4 lookups, the count at `f5f55c8`, where the same test passes; with the
  check, 3 read pairs) and `a_failed_own_lookup_costs_no_extra_read_pair`.
  A row whose own stop is dead may arm, so it keeps the check: when its
  lookup is the group's last step past the budget, that costs one read pair.

The 16-stop `no_sweep_broker_call_starts_while_a_contender_holds_the_lock`
asserts nothing about the report: its group always ends on a busy lock, so the
report never runs there.

**If the paper capture disagrees.** Should a live group not share `created_at`,
or an OTO leg carry another `order_class`, the pairing degrades to the
fallback (the display route's behaviour before this fix) and the unpaired
counter says so; reading with `nested=true` is then the follow-up.

Original entry: **The protective sweep counts a dormant bracket stop leg as
broker-held protection.** Alpaca keeps both legs of a bracket/OTO entry `held`
until the parent fills completely, and the `status=all` list carries legs and
parents as unlinked top-level orders. `plan::live_stops` counts any live
(`held` included) stop-shaped order on the reducing side, so while a bracket
entry is new or partially filled, its full-size leg reads as covering the
position: `protection_state` returns `BrokerHolds` and a settled row on that
instrument is not re-armed (a partial fill's shares have no active stop until
the entry completes). `GET /positions/protection` (gap #1) discounts it
(`protection_view::dormant_leg_qty`: the `held` multi-leg stops, at most the
unfilled multi-leg parents' quantity); the sweep does not, because changing its
predicate is an order-path change that needs its own paper run. Found by the
gap #1 review (2026-10-08). Fix: apply the same discount in
`plan::covered_qty`, or read with `nested=true` and count a leg only under a
filled parent; the sweep's `report_uncovered` should also look a recorded stop
up by id when the page misses it, as `sweep_instrument` does. Reached by:
paper, a bracket BUY LIMIT on an equity that fills partly, then compare the
sweep's `broker_holds` with the Stop column.

## `F-22` — FIXED 2026-10-10, verified on paper 2026-10-12 — the gap gate could not price a bot's market entry

**Verified on paper 2026-10-12**
(`docs/verification/2026-10-12-f22-gap-gate-market-entries.md`). bot-runtime's
own body, a SOXL market buy with an OTO stop, was sent with the service token.
It was refused 422 `overnight_gap_exceeds_daily_kill`, "priced at 127.95
(quote)". A 1-share control was placed and filled.

**What was wrong.** `submit::http::overnight_gap_verdict` priced an order at its
limit, else at the quote cache's mid (`lvc:quote:<id>`). Only the crypto venues
write that key, and bot-runtime sends market entries, so every bot equity entry
read `Unknown` and was allowed: `F-11`'s refusal held only for limit orders.

**The gate now prices a market entry** (`submit::gap_gate`, pure, with its
tests; `http::overnight_gap_gate`, its reads):
- the order's limit, when above zero, wins as before; a converted
  extended-session entry is priced at the limit it is sent with;
- else the order path's own risk quote (`quote_view::risk_quote`) when it is
  two-sided and current by `gap_check::bar_price_is_current` (the display
  route's rule). The price is `max(bid, ask)`, never the mid, because the gap
  loss grows with the price; a stop order is raised to its trigger;
- else the newest stored 1m close (`quote_view::last_bar`) when current, under
  `OVERNIGHT_GAP_BAR_READ_TIMEOUT_MS` (default 500, read at use);
- else `StalePrice` (a quote or bar existed but was old) or `NoPrice`.

Crypto is `NotApplicable` before any read (it used to cost an account read),
and an equity whose statistic is not Known stops there, with no account or
quote read. The quote is read once: `build_market_context` reuses it
(`PrefetchedQuote`), so a bot market entry with a Known statistic makes the
same paced calls as before (account, quote, clock, place), and crypto or an
equity without a Known statistic one fewer.

**Policy kept (operator, 2026-10-10).** An entry the gate cannot price is
allowed and counted by reason, as `F-11` decided. A dollar-sized DCA buy is
not checked: it is `NoSize`, allowed and counted (`F-29`).

**Order of checks in `place`.** Principal, `client_order_id` and idea; the
extended-session conversion; the #90 out-of-hours refusal; the new pure
`pre_submit_refusal` (an orphan `strategy_version`, an unusable
`protective_stop_px`), which `submit_order_with` still runs for close and
flatten; then the gate; then the write-ahead. A request that is already dead
never reaches the gate's reads or counters.

**Signals.** `overnight_gap_unknown{reason}` keeps `NoRow`, `TooFewSamples`
and `Stale` byte for byte. `NoRow` now means only a missing statistics row: a
failed statistics read is `MarketdataUnavailable`, and the other new reasons
are `UnknownInstrument`, `LedgerUnavailable`, `NoSize`, `BadSize`,
`AccountUnavailable`, `NoPrice` and `StalePrice`. New counters:
`overnight_gap_priced_total{source=limit|quote|bar}` and
`overnight_gap_refused_total{reason="Breach"}`. A bot's refusal keeps the
`overnight_gap_exceeds_daily_kill:` prefix and adds "priced at P (source)"; an
operator's breach is still a WARN, now with the price and its source.

**Unchanged:** `evaluate` (its doc's "a reducing order can never breach" was
false and is corrected: `F-28`), limit pricing (`F-27`), the stats and
positions routes.

**Tests.** `gap_gate` units (a limit wins and a zero limit is ignored; a current
quote prices at its higher side, crossed too; a one-sided or stale quote falls
to the bar; a Friday 16:00 quote is current on Saturday; a stale bar is
`StalePrice` and nothing is `NoPrice`; a stop order is raised to its trigger;
sizing by quantity, notional `NoSize`, malformed `BadSize`; the statistic's
labels are the old bytes) and a proptest (a quote never prices below the mid).
`tests/gap_gate_it.rs`, Postgres-gated, through the real handler: over budget
at the ask (422, one quote and one account read, no write-ahead); within budget
placed on one quote read; a failed quote priced from the bar; no quote and no
bar counted `NoPrice` and then refused by the risk engine as `unpriced_size`;
no statistic and crypto with no account read; a limit priced at its limit; an
out-of-hours entry and the own-terms refusals answered before any read; a
notional DCA buy placed and counted `NoSize`. All ten fail on the pre-`F-22`
handler. `submit_http_it`'s malformed-id test now seeds a Known statistic,
without which it passed whatever the order of the checks.

**web-ui.** The Overnight gap column, the strip above it and the quote-cache
banner no longer say a bot's market entry is not gap-limited. Losing the quote
cache no longer switches the check off, so its banner is amber, not red.

Original entry: **The overnight-gap gate cannot price a bot's equity market entry, so it never limits one.** `submit::http::overnight_gap_verdict` prices an order at its limit, else at the quote cache's mid (`lvc:quote:<id>`). Only the crypto venues produce `md.quotes.v1`, the gateway's only source for that key, and bot-runtime sends market entries (`sink.rs`), so every bot equity entry reads `Unknown` and is allowed: `F-11`'s refusal holds only for limit orders. The 2026-09-11 live check used a limit. Found by the gap #20 review (2026-10-08). The display route (`GET /risk/overnight-gap/positions`) prices from the newest stored 1m close instead and says so; the gate is unchanged (an order-path change: its own slice and paper run). Fix: price a market entry from the broker's latest trade or quote (one paced call, already on the order path) or the newest stored bar within a bound, and count `Unknown` by reason. Reached by: a bot market BUY of SOXL over the gap budget, in regular hours: placed, with `overnight_gap_unknown` incremented.

## `F-21` — FIXED 2026-10-09 on the paper host — nothing ran gap-stats in-cluster

Commits `94c083f` and `df860e8`; record
`docs/verification/2026-10-09-f21-gap-stats-in-cluster.md`. The `gap-stats` CronJob (`deploy/k8s/base/jobs.yaml`) runs `backfill --equities --resume --days 1095` and then `gap-stats`, weeknights at 20:40 ET. It ships in the consolidator image. Base keeps it suspended; the devbox overlay enables it, and the deploy starts its first run. That first run loaded 3,114,773 SIP minutes and wrote 5 of 5 equities with 751 gaps each. core-api logged `risk dependencies healthy again` at 01:40Z.

**Split 2026-10-14.** The row listed three things as still open. Each now has a
settled place:
- **livebox enabling the job at promotion** became `F-21a`, since fixed: CI
  refuses an armed overlay whose gap-stats job is suspended.
- **Synthetic `SYM.US` equities stay unchecked**, by design (DECISIONS 20).
  The stats job never computes them. They are human-only orders, allowed with
  a warning. This is a decision on file, not work.
  - **Amended 2026-10-18 by DECISIONS 23 (#254).** Followed equities are
    measured: the history loader runs gap-stats for each one it loads (#257),
    and the nightly run covers the followed set. A bot's entry on a followed
    equity with no known statistic is refused and counted
    (`overnight_gap_refused_total{reason="unknown_on_followed_equity"}`, #261).
    Unfollowed `SYM.US` equities stay as above: unchecked, and human-only.
- **Bot market entries** were not gap-limited until `F-22`, which was verified
  on paper 2026-10-12.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-21` | **Nothing schedules `tools/gap-stats` in-cluster, so the overnight-gap check decays to Unknown everywhere.** The statistics are only as fresh as the last manual run; past `GAP_MAX_AGE` (30 days) every equity reads `stale`, the gate fails open (allows) and bots' equity entries are no longer gap-limited. Visible now: `/capabilities.risk_degraded` reports `gap_stats_stale`, and the trading screen's gap strip and Overnight gap column (gap #20 part 1) say which instruments are unchecked. Also unchecked: synthetic `SYM.US` equities (DECISIONS 20), which the stats job never computes (human-only orders, always allowed with a warning). Fix: a CronJob in `deploy/k8s/base` running `tools/gap-stats` nightly against the marketdata DB (the devbox and livebox overlays). | `GET /risk/overnight-gap/stats` on the devbox: `summary.known` against the registry's equity count. |

## `F-18` — FIXED 2026-10-08 (`ce4226e` + review fixes), verified on paper 2026-10-12 — core-api trusted the manual ticket's protection shape

Record: `docs/verification/2026-10-12-f18-core-api-refusals.md`. The PR #217 ticket run cannot reach these paths (the ticket refuses all of them first), so they are verified by direct `POST /orders` calls listed in PLAN.md's UI-review live-paper item. core-api now refuses each shape itself: `submit::http::protective_stop_refusal` answers 400 for `protective_stop_px` on a crypto sell, on the wrong side of a known entry (a `stop_limit` judged against the tighter of trigger and limit), or non-positive (at the boundary, because that field stays out of risk evaluation by design); `risk::validate` refuses an advanced `order_class` (bracket/oto/oco/otoco; never `simple`) on crypto as `crypto_order_class` and on a fractional or notional size as `fractional_order_class`; and the fill trigger (`protect_filled`) no longer places a protective order whose side faces the broker position (`plan::opposite_side`, shared with the sweep).

Closed out of the Open table 2026-10-14.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-18` | **core-api trusts the manual ticket's protection shape** (found by the PR #217 review, 2026-10-08; the web-ui now refuses (1) on crypto and (2) and (3) everywhere, the server refuses none). (1) `protective_stop_px` on a **sell** is accepted and recorded as a post-fill row; the fill trigger protects it as a short entry and places a **BUY** (`submit/protect/plan.rs::plan`), sized by `abs(qty_available)` without checking which way the broker position faces (`protect/mod.rs::protect_filled`). On a crypto sell, which always reduces a long, that rebuys what was just sold (a market BUY when the level is inside the through-band). On an equity the BUY carries `BuyToClose`, so it protects a genuine short and the broker refuses it when the sell only trims a long (a Failed protection row and a false unprotected alarm, not a rebuy). The sweep's opposite-side retire check (`sweep_verdict`) is never reached on this path. (2) `order_class` `bracket`/`oto` on a notional or fractional size passes `risk/validate.rs` and comes back from Alpaca as a 502 "nothing placed" (measured: `docs/verification/2026-08-04-r-bl8-bot-emitted-order.md`), so the ticket offers a same-key retry that can never succeed. (3) A post-fill level on the wrong side of a known entry is only parsed at submit, then answered after the fill by a market close (`through_action`). Before PR #217 no manual order could carry `protective_stop_px` (`risk/request.rs`: "`None` for every manual order"), so (1) and (3) were bot-only and bots derive the level from spec geometry. Fix: refuse each in `risk/validate.rs` as a violation, and make `protect_filled` refuse a protective order whose side would add to the broker position. Order-path change: needs its own live paper run. | Send `side: sell` with `protective_stop_px` for a crypto instrument straight to `POST /orders`. |

## `F-17` — FIXED 2026-10-01 (PR #173) — the corrections UPDATE rewrote a 41 GB hypertable to touch 7 rows

`t_window!()`/`b_window!()` bound `t.ts_event` and `b.ts_open` from Rust-computed `$3`/`$4`, so both hypertables get chunk exclusion. Measured on the same cluster: **WAL 309 MB/s → 2 MB/s**, device **508 → 37.5 MiB/s**, `md_trades` dead tuples **237M rising → 0**. Two near-misses are recorded in the code: mirroring `window!()` with `date_trunc` excludes nothing (it is STABLE, not IMMUTABLE, so Postgres cannot fold it), and fixing only `md_trades` moves the churn to `md_bars_1m`'s 164 chunks. Guarded by `every_md_trades_statement_excludes_chunks_outside_the_window`, a test about the PLAN — the correctness suite passes with and without the predicates.

Closed out of the Open table 2026-10-14; it had sat there marked FIXED since
2026-10-01.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-17` | **The corrections UPDATE rewrites a 41 GB hypertable continuously to touch at most 7 rows.** `consolidator`'s `MARK_AMENDED` / `MARK_SUPERSEDED` (`services/consolidator/src/corrections.rs:112,121`) bound the window on the **corrections** side (`c.ts_event >= $1 …`) and reach `md_trades` only through the join `t.ts_event = c.ts_event`. TimescaleDB cannot exclude chunks from a join condition, so `EXPLAIN` plans **64 chunk nodes** — `Update on` every one of the 32 chunks, **30 of them compressed**, cost 6,553,984 — against a `md_trade_corrections` table holding **7 rows**. Measured consequence: **182,103,219 dead tuples vs 433 live** and growing, ten autovacuum workers unable to keep up, 309 MB/s of WAL, and a full checkpoint every 2.2 s. This is the source of the 1,975 GiB/day that made the machine unusable; the btrfs-CoW and `max_wal_size` fixes applied 2026-10-01 removed two *multipliers*, not the cause. Evidence: `docs/verification/2026-10-01-write-amplification-root-cause.md`. **The fix is small and the correct pattern is already in the same file** — `corrections.rs:99` bounds `t.ts_event >= m.ts_open AND t.ts_event < m.ts_open + interval '1 minute'`; these two statements just omit it. Needs a test that asserts chunk exclusion (count plan nodes), because a missing predicate is invisible to a correctness test — the UPDATE returns the right answer either way. | Run the stack for an hour and read `sum(n_dead_tup)` over `_hyper_1_%`, or `EXPLAIN` the statement and count `Update on` nodes. |

## `#168` — FIXED 2026-09-17 — a bot exit dropped the lock between its two calls

**Filed from an observation nobody acted on.** The 2026-09-16 pre-market run
(`docs/verification/2026-09-16-f3-premarket-bot-half.md` §5) recorded a
`WARN POSITION UNPROTECTED` raised at 08:01 ET over a position that was being
closed on purpose, and marked it "Not fixed here". It was the only alarm-level
line of a six-hour live run, and it was false.

**The WARN was a symptom of a race.** A bot's crypto exit was two HTTP calls:
`POST /positions/{id}/cancel-orders`, which takes **no** instrument lock, and
then `POST /positions/{id}/close`, which does. Between them the lock was free,
the protection row had just been re-armed and the balance had just been
released — so the sweep could take a read epoch mid-exit. It did, lost the race
to the close's market sell, and got `403 40310000 insufficient balance`.

**The 403 was luck.** Reproduced live on 2026-09-17 with the sweep interval
tightened to 5s: a sweep landed **3.3 seconds** into that gap and successfully
*placed* a second protective stop (`-prot-1`), taking `qty_available` back to
0. Winning the race is the worse outcome — the close then finds nothing to
sell, which is R-BL10 from the other side.

**It was a leftover, not a new defect.** The bot's pre-exit cancel was written
2026-08-04 (`f622d5e`, R-BL10), when `close_position` did not cancel. That
handler learned to cancel a reserved balance itself, under the lock, on
2026-08-17. The *equity* arm was cut over to a single call on 2026-08-20
(`16bf4e4`) after a trailing cancel killed three live closes — "Cancelling
twice is what broke it." The crypto arm was never cut over.

**Fixed in two parts.**

1. **One locked call.** `CloseRequest` gains an additive `cancel_resting`
   (`#[serde(default)]`, so web-ui, the MCP server's `json!({})` and a bodyless
   operator `curl` are byte-identical on the wire). `close_position` runs the
   symbol cancel inside the lock it already holds, gated on the broker actually
   holding a position (#136), and **re-reads** availability afterwards so the
   older `balance_is_reserved` branch does not fire a second cancel. A cancel
   that fails refuses the close — including a non-zero `failed` tally, which
   `cancel_open_orders_for_symbol` reports in its `Ok` arm and which an earlier
   draft of this fix pressed straight past into a misleading
   `409 nothing closeable`.
2. **An honest alarm.** `Protected::Blocked` is a placement the broker refused
   because the balance is committed elsewhere. The row stays flagged and the
   next sweep retries exactly as `Failed` does; it is logged at INFO with its
   own counter, and `ProtectStats::failed` keeps meaning "genuinely could not
   protect". Classified by **re-reading the broker**, never by parsing vendor
   error text — the rule `submit/alpaca.rs:27-33` states and the
   duplicate-key recovery beside it already follows.

Part 2 is not a blind spot: `nothing_to_protect` already treated this same
condition as an INFO whenever `qty_available` read zero *before* a placement
was attempted, so this only makes the after-the-fact path agree with it. The
standing guarantee remains `report_uncovered` (#162), which judges live broker
stops against the position and is indifferent to `qty_available`.

Verified live on paper: `docs/verification/2026-09-17-bot-exit-lock-gap.md`.
The `Blocked` path is proven by fault injection rather than live, because it
needs the very race this fix prevents; both its test and its control were
mutation-checked.

## `F-14` — FIXED 2026-09-08 — provenance, derived rather than re-ingested

The panel now says where its P&L came from: realized P&L per symbol, the
broker costs that were already being recorded, and all-time P&L against real
lifetime funding. This was filed as `F-14a` mid-change when only the first two
had landed; the funding half followed the same day, so the split is recorded
here rather than left in the Open table.

**The original entry was substantially stale, and one of its proposals would
have been a mistake.** It said `FILL`, `FEE`, `CFEE` and `JNLC` were all
"unreachable from the platform today". Three of the four were already reachable:

| The entry said | Measured 2026-09-08 |
|---|---|
| no route over the activities API | `submit/alpaca.rs` `list_activities`, page-token paging, RateGate-paced |
| `CFEE` unreachable | in-kind leg to `position_adjustments` (B5-BL9); cash leg to `account_costs` (B5-BL9a) |
| `FEE` unreachable | `TAF`/`REG`/`CAT` to `account_costs`, ingested by `reconcile::sweep` |
| needs a server-side FIFO | `leaderboard/fifo.rs` already keeps per-INSTRUMENT lot books internally |
| `JNLC` unreachable | true — the only accurate item, and now fixed (below) |

**`FILL` activities are deliberately NOT ingested.** `oms_orders` already holds
every fill that moved this account, including orders the platform never placed:
migration `0015` reclassifies those `origin = 3` and KEEPS them precisely
because "it is broker truth: it moved the account". Paging Alpaca's `FILL` rows
would have built a second source of truth for facts we hold, and it would have
cost rate-limit budget on every panel load. `GET /account/pnl` makes no
outbound broker call at all.

That choice is load-bearing rather than merely cheaper: the AAPL fills on this
account are ALL `origin = 3`, so the strategy leaderboard drops them (there is
no key to credit) and the per-instrument view is the only surface that can show
them.

**The trap, found by mutation-testing rather than by reasoning.**
`realized_pnl_by_instrument` excludes synthetic handover fills, and the first
test written for that passed with the filter REMOVED. A handover is a matched
close+open at the same mark, so once the position later closes for real the
totals telescope and both paths agree. The defect only appears while the
position is still OPEN: a handover would report realized P&L on an account that
sold nothing. The test now pins that case and fails without the filter.

**Verified against the real k3d ledger, and hand-checked.** The endpoint
returned 4 instruments and 2 cost buckets; two were recomputed by hand from raw
`oms_orders` rows and matched to the last digit:

    AAPL.US  -0.24        (307.30/306.76/306.97 -> 306.97 x3, then 306.75 -> 306.63)
    SOXL.US  -0.059999    (+37.590003 - 0.58 - 135.970002 + 98.90)
    SOXS.US  -36.060015
    BTC-USD.X -0.725306518955
    cost[1] Crypto fee (cash leg)   -0.54
    cost[2] Equity regulatory fee   -0.61

**A second defect closed on the way.** `account_costs::total` and
`totals_by_kind` were written when B5-BL9a landed and had **never had a
caller**. Every fee the reconcile sweep recorded was invisible to every surface.
They are read now.

**Costs are reported BESIDE realized P&L, never inside it.** They carry no
symbol and are batched across trades, so allocating them to an instrument would
be invented — the same refusal `submit::account_costs` already documents. The
panel states that in words rather than leaving the operator to infer it, and a
test pins the sentence.

### Funding (`JNLC`) — and the windowing trap it walked into

`account_funding` records the journal rows, so all-time P&L is
`equity - net_funding`. The account's entire funding history is **one row**:
`net_amount 30000`, `date 2026-03-26`. That payload was captured with curl and
is the fixture verbatim, per the standing rule that goldens are captured and
never hand-written.

**The funding walk deliberately does NOT use `deps.lookback`.** That window
bounds a walk over ORDERS, which are continuous, and defaults to 24 hours
(`RECONCILE_LOOKBACK_SECS`). Funding is not continuous. Measured against the
live paper account rather than reasoned about:

    after=2000-01-01T00:00:00Z  ->  HTTP 200, the 30000 row
    after=now-86400s            ->  []

So a windowed walk would have reported lifetime funding as **zero, forever**,
and an all-time P&L computed against zero funding reads the entire account
balance as profit — a $30,000 error against a balance of roughly that. There is
no knob for this bound, because a knob here is a knob that silently makes the
total wrong. Re-walking from inception costs one page per sweep and
`ON CONFLICT DO NOTHING` makes the re-read free — which is why the primary key
on `broker_activity_id` is load-bearing here rather than merely tidy.

**`None` is not zero.** `account_funding::net_total` returns `Option`: `None`
means no journal has ever been ingested (sweep disarmed, or not yet run) and
`Some(0)` means the broker really moved no net cash. The panel suppresses the
all-time line on `None` and says why, rather than substituting zero. A test
pins that the balance is never rendered as profit.

**Funding is not a cost.** It is cash across the account boundary, not a gain
or a loss, so it is its own table rather than another `account_costs` kind —
folding them would make `costs_total` mean two things and put the deposit into
a P&L figure.

**Not built, deliberately: `GET /account/activities` as a raw paged
passthrough.** The entry proposed it, but that is an audit browser — a
different feature from P&L provenance — and nothing in `F-14` needs it once the
above lands. Recorded here rather than dropped silently.

**Not yet seen in a browser.** The render tests are mutation-checked (forcing
the empty branch fails two of them), and no `use_server_future` was added, so
the dioxus#2389 hydration failure cannot be reintroduced by this change. But
per CLAUDE.md a green suite is not evidence a screen was watched, and this one
has not been.

## `F-12` — FIXED 2026-09-06 — the fixture, not the thresholds

All three of `agent-runner`'s Postgres-gated tests pass, run repeatedly and
fully parallel. The last entry named the cause correctly and this closes it:
**the fixture was wrong, and no threshold moved.** `PROMOTION_BACKTEST_MIN_BARS`
is still 500 and `PROMOTION_MIN_TRADES` still defaults to 1.

The two approval tests were failing because core-api's own backtest gate
(`recompute_via_env`) could not find bars, and the fixture missed it on four
independent axes at once — which is why every previous attempt fixed one and
broke another:

| Axis | The fixture did | The gate reads |
|---|---|---|
| Symbol | seeded under the STRATEGY id | the SPEC's universe (`AAPL.US`) |
| Database | the registry's own pool | `MARKETDATA_DB` |
| Clock | `10 * DAY_NS` — 1970 | `[now_unix_ns() - 30d, now)` |
| Shape | 6 day-spaced bars, `volume 0` | 500 regular-hours bars that still roll up into enough `1d` candles to trade |

`services/agent-runner/tests/common/mod.rs` is the new shared harness. Two
choices in it are load-bearing and should not be "simplified" away:

- **It resolves the database with `marketdata_store::PgConfig::from_env()` —
  the same call the code under test uses**, rather than taking a second
  `*_TEST_URL`. The fixture and the gate then cannot disagree about which
  database holds the bars, which was axis 2.
- **It decides which minutes are regular hours by asking
  `Session::UsRegularHours::admits`**, the exact predicate
  `marketdata_store::fetch_bars` filters with, instead of computing 09:30 ET
  itself. A hand-rolled window would be a second definition of the session,
  free to drift on DST, and bars the reader then silently drops look identical
  to a broken gate.

**A fifth defect surfaced once the bars were right**, and it had been hiding
behind them: `factory_schedule_it` looked its result up under the mock's spec
id, but `pipeline::run` overwrites that with `lineage::lineage_id(instrument,
objective, …)` so versions stack on one lineage. The row was always written as
`msft-us-1da5`; the test's final `get_by_id` could not have passed since
lineage ids landed. It now derives the id by CALLING `lineage_id`, so a change
to the scheme moves the test with it.

Two further fidelity repairs came with it. `FactoryDeps::pool` is now the
marketdata pool, matching `main.rs` — the test previously handed it the
registry pool, so the factory and the gate read different databases and the
test could not have proven the chain even with correct bars. And the seeded
`volume` is 1, not 0: the backtester's volume gate treats a zero-volume bar as
"nothing traded" and fills nothing against it.

Measured, not asserted in the abstract: core-api's own verified backtest over
the fixture returns **2 trades, Sharpe 7.70, max drawdown 0.005%, total return
7.12%** — against floors of 1 trade and Sharpe 0 and a 25% drawdown ceiling, so
nothing sits on a boundary. The series runs the hand-checked `sma_cross(2,3)`
shape through twice for that margin, deliberately: one pass gives exactly one
trade, and this repo already ships a `min_trades` of 10 in its k3d ConfigMap.

The approval test now also asserts what core-api WROTE, not just the status it
returned — `report->'backtest'` holds core-api's own numbers with
`num_trades >= 1`, and `claimed_backtest` preserves the submitter's. An
`Approved` status alone cannot tell "we ran it and it passed" from "we approved
without measuring", and those were confused for weeks.

Falsified rather than assumed: with `PROMOTION_BACKTEST_MIN_BARS=100000` the
approval flips back to `Rejected`, which is the evidence that the seeded bars
are what carries the verdict.

Verification: `cargo test -p agent-runner --no-fail-fast -- --ignored` green
three times in a row at full parallelism, plus `cargo test --workspace` (exit
0, 88 suites), `cargo clippy --workspace --all-targets -- -D warnings` (exit 0)
and `cargo fmt --all --check` (exit 0). Recipe in each test's module doc: one
throwaway `postgres:16` holding both `trading` and `marketdata`.

## `F-13` — FIXED 2026-08-22 — the claim was never dropped; it was never shown

**The entry above was wrong about the defect, and right that something was
missing.** Filed 2026-08-22 from a single observation — `report->'violations'`
read back as core-api's lone `BacktestUnavailable` with the submitter's
`StatedNeqRecomputed` nowhere in it — and concluded the claim was discarded and
the stated-vs-recomputed comparison unauditable.

Measured the same way it was filed, against a throwaway Postgres:

```json
"claimed_violations": [ {"StatedNeqRecomputed": {"metric":"RiskReward","stated":"2.5","recomputed":"1.37","enforce":true}} ],
"violations":         [ {"BacktestUnavailable": {"code":"backtest_unavailable"}} ]
```

`record_authoritative_violations` (`core-api/src/strategy_registry/http.rs`)
copies the submitted array to `claimed_violations` **before** overwriting
`violations`, deliberately mirroring `backtest`/`claimed_backtest` so there is
one pattern for "authoritative value wins, the claim is kept for audit". The
open question the entry posed — append both tagged by origin, or keep the
replacement and record the claim elsewhere — was already answered in code by
the second option. The filing session read one field and not its sibling.

**What was actually broken: nothing outside `http.rs` had ever read either
`claimed_` field.** Both were written for audit the day core-api started
overwriting the authoritative ones, and no consumer, screen or query has read
one since. On the operator's own promotion list
(`web-ui/src/screens/strategy_detail.rs`) that had two consequences:

- a `StatedNeqRecomputed` **the submitter reported against itself** — the exact
  artifact CLAUDE.md's "never trust model-stated numbers" rule turns on —
  appeared on no surface at all; and
- on the path where core-api could not verify a backtest, `backtest` is
  *removed* rather than zeroed, so the row rendered **no backtest line**, which
  reads as "no number" when the truth is "a number nobody stood behind".

Fixed by rendering both provenances and always labelling which is which: the
authoritative pair in the ordinary weight, the claim muted and named as the
submitter's. An identical claim is suppressed rather than shown twice —
core-api leaves the submitter's array in place on the one path where it
evaluated nothing itself, and two identical lists under two headings would
invent a disagreement.

Pinned rather than reasoned about, both mutation-confirmed (removing the
`claimed_violations` copy fails the first; forcing the claim list off fails the
second):

| What | Where |
|---|---|
| The claim survives the write, verbatim | `strategy_registry_http_it::get_promotions_returns_pass_and_fail_rows_newest_first` |
| The screen renders it beside ours | `strategy_detail::tests::promotion_entry_renders_the_submitters_claim_beside_ours` |

**Verification, and its one hole.** core-api was run against a real Postgres
with a seeded promotion carrying both arrays, and `GET
/strategies/f13-demo/promotions` returned `violations` and
`claimed_violations` side by side over an authenticated session. The screen
itself is proven by an rsx render (`testing::render`), NOT by a browser: `dx
serve` could not build on this workstation at all — every asset write failed
`EUCLEAN`, `BTRFS error ... folio 5980160 is fixup with an empty fixup
bitmap`, on every fresh inode, on two separate subvolumes.

**Correction 2026-09-03: the disk-damage explanation recorded here was wrong,
and the build blocker is now fixed.** *(The first half of that still holds. The
second half does not — the blocker was not fixed; see 2026-09-08 below.)* This paragraph used to say a `btrfs
scrub` had found one uncorrectable checksum error and that the bad block and
the `EUCLEAN` were plausibly one event. A full scrub of `/home` now reports
**no errors found** across 518.13 GiB with **0** read/write/flush io_errs,
while `dx` still failed — on a brand-new inode each time. The counter that
suggested damage, `corruption_errs`, is **cumulative and survives a clean
scrub**: it is a tally of history, not a statement about the filesystem. The
August error is gone with the file that held it.

**Superseded — see the 2026-09-08 correction directly below.** The actual
cause is the **size of the linked debug binary**. The container
image builds release and never hit this — its `server` binary is 27,854,160
bytes — while the host builds `server-dev` with DWARF inlined at ~287MB. Same
source, same filesystem; only the large file trips btrfs's large-folio
writeback, which is a write-side path a read-side scrub cannot see. Fixed by
`[profile.dev] split-debuginfo = "unpacked"`: the binary drops to 107MB across
4,634 sidecar .dwo files, and `dx build --platform web` exits 0. What was
correct all along is that the fault is the workstation's and not this repo's:
a plain 287MB copy+fsync of the same binary succeeds, as does mmap+msync.

**Correction 2026-09-08: the size explanation above is wrong too, and
`split-debuginfo` did not fix this.** It is kept verbatim because commit
`5be46b8` cites it, and because the shape of being wrong twice about the same
symptom is the useful part. Re-measured on the same workstation: the setting
**is** present and applying — 64,931 `.dwo` sidecars, binary at **108,864,632
bytes**, which is exactly the post-fix size the paragraph above quotes — and
`dx build` on `/home` still dies:

```
Failed to sync file after writing assets
  Structure needs cleaning (os error 117)
```

Every operation the size theory predicts would fail, succeeds on that same
filesystem: a 20MB write+fsync under `target/dx`, a write+fsync in the exact
output directory, `fsync` on both of those directories, and a full copy+fsync
of the 108MB binary itself. That last one is reported as succeeding in the
paragraph above, where it is offered as evidence for the workstation being at
fault — it is equally evidence against the size being the mechanism, and was
already on the page when the size conclusion was written.

What works is moving the build off `/home` entirely:

```sh
CARGO_TARGET_DIR=/tmp/dxtarget dx build --platform web   # exit 0
```

`/tmp` is tmpfs here. Same source, same binary, same size; only the filesystem
differs. So the fault is **btrfs on `/home`**, on a write-side path — and a
scrub reporting no errors does not exonerate it, because a scrub is a read-side
check. The one claim that has survived all three explanations is that this is
the workstation's fault and not this repo's. Not root-caused further.

**Do not reach for `dx serve` as the way to build for a browser check.** It
clobbers the client bundle: the served HTML carries dx's hydration bootstrap
but no `<script src>` for the wasm, so nothing hydrates, and a login form falls
back to a native GET submit that puts the password in the query string. Build
with `dx build --platform web` and run the emitted `server-*` binary directly
(found while doing F-14's browser check, 2026-09-08).

**The browser check has now been run (2026-09-03) and passes.** With the dx
blocker gone, a real Chrome loaded `/factory/btc-1h-mean-reversion` from the
k3d stack as a **cold full-page load** over an authenticated session. Result:
**zero console messages** — no `RequireAuth` hydration TypeError — and the
promotion history renders our recomputed figures beside the submitter's, each
claim labelled `claimed by the submitter, measured over its own window`, with
the violation row reading `SharpeBelowMin stated=— recomputed=-5.3922...`.
That last shape is the point of F-13: a submitter that stated nothing is shown
as stating nothing, next to the number we computed ourselves.

`f13-demo` does not exist outside the local fixture, so the check used real
cluster data — `btc-1h-mean-reversion` v145, which carries one entry in both
`violations` and `claimed_violations`.

One trap found while doing it: navigating straight after login races the
post-login redirect and lands on `/`, which looks exactly like the detail
route bouncing. It is not — SSR returns 200 for the route throughout. Let the
login settle, then navigate. The
change adds no hook and no fetch (it reads two more keys off a `Value` already
in the prop), so it cannot reintroduce the `RequireAuth` hydration crash — and
per CLAUDE.md a green suite is not evidence that it was watched.

That integration test's comment used to state the claim was discarded and cite
`F-13` for it. A wrong comment in a passing test is how this entry was filed;
it now asserts both halves, because asserting only the authoritative one is
what left room for the mistake.

---

## `F-11` — FIXED 2026-09-04 — the overnight stop is weaker than it reads

**Fixed** by capping overnight exposure so a p1 gap loss sits inside the
daily-loss kill budget. Bots breaching it are refused `422
overnight_gap_exceeds_daily_kill`; the operator is warned and allowed through.
Design `docs/superpowers/specs/2026-09-03-overnight-gap-sizing-design.md`,
plan `docs/superpowers/plans/2026-09-04-overnight-gap-sizing.md`, live paper
verification `docs/verification/2026-09-04-f11-overnight-gap.md`.

Statistics come from `tools/gap-stats` over real bars, not from the prose
below: SOXL p1 **-13.51%**, SOXS **-14.38%**, MSFT **-3.00%** over 746 gaps
each — reproducing the independent measurements in this entry from a different
window and a different vendor series.

**Three-valued, deliberately.** `Unknown` (no row, too few samples, stale
window) ALLOWS the order and increments `overnight_gap_unknown`. Failing closed
would block every unmeasured instrument and all crypto; failing open silently
is the SP3 B5 / `F-7` shape. Crypto is `NotApplicable`, which is a different
thing from `Unknown` and is kept different.

**Two deviations from the design, both recorded in the code:** the kill
percentage is platform-level (`SUBMIT_OVERNIGHT_GAP_KILL_PCT`, default 5)
rather than the ordering spec's own, because the submit path has no
spec-by-strategy_id lookup; and the operator-warned branch was unit-covered
only until **2026-09-11, when it was run live** — the same over-budget `SOXL`
order was refused 422 for the bot token and placed (then cancelled) for an
authenticated operator, with the WARN in core-api's log. See the follow-up in
`docs/verification/2026-09-04-f11-overnight-gap.md`.

The original entry follows.

## `F-11` — filed 2026-08-21 — the overnight stop is weaker than it reads

Found while measuring the risk of extended-hours ENTRIES, and it turned out to
be a finding about the system we already run rather than the one we were
designing.

Overnight gaps, `open` vs previous `close`, two years of SIP daily bars to
2026-08-20:

| Symbol | p50 | p5 | p1 | worst | nights worse than −3% |
|---|---|---|---|---|---|
| `SOXL` | +0.45% | −8.41% | −14.44% | −21.53% | **18.5%** |
| `SOXS` | −0.36% | −9.21% | −15.01% | −19.69% | **25.7%** |
| `AAPL` | −0.02% | −1.48% | −4.48% | −9.45% | 1.6% |
| `MSFT` | +0.03% | −1.58% | −3.19% | −8.64% | 1.4% |
| `SPY` | +0.09% | −1.03% | −2.10% | −3.99% | 0.6% |

A stop does not fire outside regular hours — it defers to the open (`F-3`/R7).
So a position carried overnight is protected at the OPENING PRINT, not at the
stop level, and on a 3x ETF those differ by a lot roughly one night in five.

**Principle #6 is satisfied in form and weakened in substance.** A broker-held
stop exists, which is what the principle requires and what every report checks.
What no report says is that on these instruments it is jumped often enough that
the realised loss distribution has a fat tail the stop distance does not
describe.

Not fixed because the fix is a policy question, not a defect repair. The
candidates: size overnight exposure so the p1 gap sits inside the daily-loss
kill; refuse to carry leveraged-ETF positions overnight at all; or surface
gap-adjusted risk in the promotion gate so a spec is judged on what its stop
actually delivers. All three are operator calls.

Live as this was written: `soxl-long-only` holds 9 shares behind a stop 3.9%
below entry, over a two-day weekend. Position size makes the absolute risk
trivial today; the structure is what matters as sizing grows.

## `F-10` — FIXED and PROVEN LIVE 2026-08-21 (`fec9775`, `e475f70`)

**Closed by a real bot entry, not by a test.** After the fixed image rolled,
`soxl-long-only` placed the first equity bracket a bot has ever had accepted:

```
capy-bf3a230c-…  SOXL.US  status=submitted  http=202
  request.take_profit.limit_price = 130.29     <- 2dp
  request.stop_loss.stop_price    = 115.81     <- 2dp
  protective_stop_px=115.81  protection_shape=attached
broker: SOXL qty 9  avg 120.567778  qty_available 0   (legs reserving)
```

Both legs land on the penny, the order was accepted where 49 identical-shaped
ones were refused, and the fill is bracket-guarded. The `take_profit`/`stop_loss`
columns above come from the echo added in `e475f70` — before it, this row could
not have shown the legs at all.

Note `qty_available 0` with the stop leg absent from `?status=open`: that is the
`held`-leg behaviour `4c360a5` fixed, showing up again in ordinary operation.

Deployed by building uniquely-tagged images and pushing to the k3d registry
rather than `tilt up` or a hand-applied overlay — the `:dev` reset and the
cached-layer trap both avoided, and each pod's `imageID` compared against the
pushed digest. The `replicas: 0` anchor did its job: only it was patched, and
`strategy-controller` rolled all three runners itself (`rolled=3`).

## Original report — code FIXED 2026-08-21 (`fec9775`, `e475f70`)

`soxs-intraday-mean-reversion` failed 47 consecutive entries and `soxl-long-only`
two more, every one of them Alpaca `42210000`:

```
invalid take_profit.limit_price 49.582960000000000042508219167.
sub-penny increment does not fulfill minimum pricing criteria
```

**Not intermittent.** `mark * (1 ± pct)` essentially never lands on a penny, so
this refused *every* equity bracket a bot has ever placed. It hid for two days
because a refused submission is just a row: `status='failed'`, no position, no
alarm, and the bot logs the error and waits for the next bar. The count is the
tell — 47 identical failures is not a market condition.

**Rounded at the action site, not in core-api's mapper.** The mapper is the
tempting place (one order path, every caller covered) but rounding there makes
the price the risk engine validates, the price in `order_submissions.request`
and the price Alpaca receives three different numbers — the same silent
coercion shape finding `I4` already calls a defect. Crypto keeps full precision;
this is an equity tick rule and a sub-dollar pair would lose real resolution.

**A second defect it exposed.** `RequestEcho` did not carry `take_profit`, so
the failed rows could not explain their own rejection — the broker named a
field the audit record did not contain. Fixed in `e475f70`; both legs are
recorded now.

Verified live on paper by A/B through core-api against the real rejected value:
unrounded reproduced `42210000` verbatim (502), rounded was accepted (202),
entry priced 20% below the touch so it rested unfilled. Account left flat.

**Why this was held Open until deployed:** the fix proven at the vendor is not
the fix proven in the cluster. Closed once the image rolled and a bot entry was
observed accepted — see the record above.

## `F-7` — FIXED 2026-08-21 (`c332595`, `4c360a5`) — the sweep could not see an unprotected equity position

**Verified live on the paper account.** Record:
`docs/verification/2026-08-21-f7-equity-rearm.md`. Both halves proven: the
crypto/retirement half on 2026-08-20, the equity re-arm on 2026-08-21.

A manual bracket (SOXL 2 @ 118.96) recorded `protective_stop_px=114.15`,
`protection_shape=attached` — the first equity entry ever to record either. The
sweep read `broker_holds: 1`; both legs were then cancelled, leaving the
position genuinely naked (`qty=2 avail=2`); the sweep re-armed it **in ~40s**
with a plain `stop`/`gtc` at 114.15. Account left flat.

**A second defect was found DURING that test, inside the fix itself.** Alpaca
holds a bracket's stop leg at `status=held` while the take-profit rests at
`new`, and `?status=open` excludes `held` — so `protection_state` saw only a
`limit` and called a guarded position unprotected. It escaped stacking a second
stop only because the bracket reserves the balance and `protective_qty` zeroed
the order downstream. `is_live_order_status` already allow-listed `held`; the
query starved it. Fixed in `4c360a5`.

**Two lessons worth keeping.** Waiting for the bot to produce a test position
was the wrong plan — v58's SMA cross was bearish all day and could not fire; a
manual bracket produces an identical row on demand. And the unit test that
missed the `held` bug fed `protection_state` a hand-written order object the
vendor never emits: right about the predicate, silent about the pipe feeding it.

### Not fixed, deliberately

The `"protective stop placed"` log prints a `limit_price` for equity stops that
carry none. Cosmetic; `to_alpaca_body` sends the right body.

### Verified live, 2026-08-21 04:47 UTC

The two BTC ghost rows from 2026-08-17 retired against real broker answers:

```
ProtectStats { wanted: 2, placed: 0, not_settled: 0, failed: 0, broker_holds: 0, retired: 2 }
protection obligation retired: the position no longer exists   x2
```

The sweep had to receive a genuine 404 from `position_snapshot` to do that — it
could not have retired them off the flattened `qty_available` reading, which is
the distinction the fix turns on. The four-day `not_settled: 2` resting state
is gone.

### A consequence found while verifying: the fix is NOT retroactive

Every SOXL entry in `order_submissions` is `order_class: bracket` with
`protective_stop_px` NULL — those rows predate the fix and can never be
backfilled, because **`RequestEcho` (`submit/db.rs:320`) does not persist
`stop_loss`**. The level a bracket is holding was never written down in any
form. So the fix protects positions opened from `c332595` onward, and the
position held at the time of the fix stayed exactly as exposed as before.

*Follow-on — DONE 2026-08-21.* `stop_loss` is now echoed into
`order_submissions.request` (and `order_rejections.request`, same converter).
Proven live on paper, not just in tests: an `AAPL` bracket (buy 1 @ limit
247.74, tp 278.70, sl 216.77) stored
`"stop_loss": {"stop_price": "216.77", "limit_price": null}`, and Alpaca's own
`?nested=true` legs read back `type=stop stop_price=216.77 limit_price=null` —
the record matches the order the broker actually holds, null limit included.
Entry deliberately priced 20% below the touch so it rested unfilled; cancelled,
account left flat.

This does **not** make the pre-`c332595` rows recoverable — nothing can — but
from here the level a bracket holds is written down independently of
`protective_stop_px`, so the derivation has a source to be checked against.

### The original defect, as found

Found 2026-08-20 after `soxl-long-only` held 9 shares of a 3x leveraged ETF for
**ten hours with no broker-side stop**, through a `RECONCILE_ENABLED=true`
deployment whose entire purpose includes re-arming protection. Nothing noticed.

**The sweep is not broken; it was never able to see this case.**
`submit::protect::db::SELECT` is:

```sql
WHERE s.protective_stop_px IS NOT NULL
  AND s.protective_order_id IS NULL
```

`protective_stop_px` is metadata a caller sets when it wants core-api to place
a stop AFTER the fill — the crypto shape, because Alpaca refuses an attached
bracket on crypto (R-BL9). An equity entry does the opposite: the stop rides
along in the bracket legs, so nothing sets `protective_stop_px`, so the row
never satisfies the first clause and is never a sweep candidate.

That is coherent while the bracket legs live. It stops being coherent the
moment anything cancels them — and `close_position` cancels them by design
whenever the balance is reserved, which for equities is always (see the
`qty_available` finding in the FIXED entry below). The window between "legs
cancelled" and "close filled" is unguarded by construction, and if the close
does not fill, that window has no end and no observer.

So the two protection shapes have asymmetric recovery:

| | protection held | our record | sweep can re-arm |
|---|---|---|---|
| Crypto `PostFill` | we place it after the fill | `protective_stop_px` | **yes** |
| Equity `Attached` | broker, inside the bracket | none | **no** |

**What a fix has to do.** Stop deriving "wants protection" from our own
submission metadata, and derive it from the position instead: a held position
with a `strategy_id` and no live protective order at the broker wants one,
whatever shape placed the original. That means the sweep reads broker positions
and open orders rather than only `order_submissions`, and it needs the stop
price — recoverable from the spec's `stop_loss_pct` against the entry fill, or
recorded on the entry even for the attached shape.

Cheapest partial mitigation, if the full change is deferred: have the equity
entry record `protective_stop_px` even though it does not use it for placement,
purely so the row becomes visible to the sweep once
`protective_order_id` is cleared. That leaves the derivation wrong in principle
but closes the observable hole.

**Not a theoretical gap.** It was reached by an ordinary bot exit on an ordinary
session, and the position was only re-protected because a human looked.

## `F-8` — FIXED 2026-08-19 (`d58e65d`) — a cold start replayed history through the live order path

`bus::Consumer` sets `auto.offset.reset = "earliest"`, so a newly activated
strategy — or any runner that restarts or rolls onto a new image — gets a fresh
consumer group and replays the topic's whole retained history through the LIVE
dispatch path.

Activating `soxl-long-only` v58 at 20:10 ET replayed ~36 hours of buckets in
under a minute and submitted a market entry four hours after the close. **Only
the broker stopped it**: Alpaca returned 422 `42210000` because the stale
bucket's price made `stop_loss.stop_price` invalid against a live `base_price`.
Our own risk engine passed the order. A slightly different stale price would
have opened a real position on a previous session's signal.

The session gate neither caught it nor should have — `may_open_position`
constrains only `Extended` specs, on the sound assumption that a `regular` spec
sees only in-session bars. That assumption held. The bar WAS in-session; the
submission was hours late. **Bar age is a different question from bar session.**

Fixed: a closed bucket older than three timeframe widths (floored at 10 minutes)
warms the indicators through `warmup::neutral_ctx` and reaches nothing else.
Three widths because a bucket is only emitted once a later bar arrives, so a
healthy live bucket is already ~2 widths old. Gated in the consume loop, not in
`on_closed_bar`, because that function reads positions and equity per bucket —
the replay fired two HTTP calls per historical bar.

Proved by A/B on identical input: consumer group seeked back to start, the same
147 buckets replayed, **147 skipped and 0 orders**, where the pre-fix run on the
same input produced one.

## `F-9` — FIXED 2026-08-20 (`16bf4e4`) — an equity exit cancelled the close it had just issued

Two code paths cancelled the same symbol's orders, in the worst order:

```
16:16:04Z  bracket legs canceled   (close_position, correctly)
16:16:06Z  sell market submitted   (the close)
16:16:07Z  sell market CANCELED    (the sink's trailing cancel)
```

Three times in one session. Each time SOXL kept its 9 shares and lost its
116.40 stop, and every individual call reported success. This is what produced
`F-7`'s ten unguarded hours.

**The false premise, and it was load-bearing in two places.**
`Protection::Attached` closed FIRST and cancelled after, documented as safe
because "an attached bracket does NOT reserve the position". Never tested, and
false: a resting sell order against the whole position takes `qty_available` to
0 for equities exactly as a crypto stop_limit does — measured directly, `SOXL`
qty 9, **qty_available 0**, one resting sell stop. So `close_position`'s
`balance_is_reserved` gate fires for equities too and cancels the bracket
itself, which is correct, and which the same premise had led to adding in
`3eda099` the day before. With both halves cancelling, the trailing one had
nothing left to sweep up except the close.

The equity exit now issues the close and nothing else. Crypto still pre-cancels
(R-BL10). The comment asserting the opposite is corrected rather than deleted —
it is the reason the bug was introduced, and it was confident.

### Deliberately not fixed, and why

Not defects. Recorded because each looks like one, and each has already been
proposed as a fix at least once.

| Thing | Why it stays |
|---|---|
| `SUBMIT_MAX_QUOTE_AGE_NS` is 30s even though the quote cache now supplies sub-second quotes | Tightening it would reintroduce the original defect on the **fallback** path, which is REST-only and genuinely needs the generous bound — and that path is live exactly when the cache is down, the worst possible moment to start rejecting orders. |
| `/api/{orders,positions,ledger_positions}` answer `500` on a disarmed deployment | `forward_get_json` already returns a clean `"<what> unavailable"`. The `500` is Dioxus's transport for an `Err` out of a `#[server]` fn, and `Err` is the correct representation of "could not read it". |
| Superseded `trading-config-<hash>` ConfigMaps accumulate | The price of re-enabling the content hash so config edits actually roll pods. A few KB, referenced by nothing live (a finished gap-stats Job may name one; `assert_disarmed.py` skips finished Jobs). Vastly better than a fleet silently running stale config, which is what the alternative produced twice in one day. |
| The Dockerfile's `COPY . .` rebuilds every service on any file change | Real friction (~10 minute deploy cycles, the Rust toolchain re-downloaded per service) but a build-time cost, not a defect. Fixing it means restructuring the build context and dependency caching. |

### Closed 2026-08-12 — `O-1`, the NTP warnings

**Not a defect, and the entry that raised it was wrong twice.** Worth keeping
because the wrong reading was reached from real evidence and would be reached
again.

The claim was that NTP fails cluster-wide and might be corrupting latency
figures. What is actually true:

- **The clock is fine.** `/healthz` on core-api reports
  `{"state":"ok","offset_ms":1,"checked_secs_ago":34,"threshold_ms":250}` — synced
  to **1ms**, sampled 34s earlier.
- **Nothing derives a timestamp from it.** `offset_ms` is never read outside
  `clock.rs`; `common::time::now_unix_ns` reads `SystemTime` directly. The
  monitor feeds `/healthz` and `/readyz` and nothing else, so no latency figure
  or `ts_recv_ns` was ever adjusted by it.
- **The drift guard is armed, not inert.** A second wrong theory held that
  `ready()` could never fail because `Skewed` is unreachable without a
  successful sample. Samples succeed; state is `Ok`.
- **NTP is reachable from inside the cluster** — verified from a pod against
  `pool.ntp.org`, `time.cloudflare.com` and `time.google.com`, connected and
  unconnected sockets alike. The earlier "UDP 123 appears blocked" guess was
  wrong.

The failures are individual `pool.ntp.org` members timing out — a rotating set
of volunteer servers, roughly one failure per 10-25 minutes against a 60s
sample. Self-healing, and the log timestamps said so all along: they were
minutes apart, not every interval, which is the detail that should have been
read first.

What *was* real: every one of those transients logged at `warn`, so a healthy
system emitted a steady trickle of alarming lines on nine services forever. That
is how operators learn to skip warnings, and it cost a full investigation here.
Severity is now by consequence — `debug` while a recent good sample stands,
`warn` only once the state is `Stale` or `Unknown`, which is precisely when the
guard has actually gone blind.

### Closed 2026-08-11/12

Found by running the platform — a browser, a real socket, a live venue capture.
Every one had passing tests either side of it, which is the reason none had been
found by reading.

| Entry | Outcome |
|---|---|
| Live quotes never reached the browser | **Five defects on one symptom** (`reconnecting…` + em-dash prices, indistinguishable from a quiet market), each alone sufficient, so fixing any one changed nothing visible. Traefik ranks routers by **rule string length**, so `PathPrefix(/)` outranked `Path(/ws)` and swallowed the WebSocket; `CORE_API_URL` was unset so the gateway asked *itself* for `/auth/me` and 401'd everyone; neither failure logged anything; no market feed was enabled at all; and Kraken v2 rejects `XBT/USD`. Commits `2bc035a`, `c019377`, `b8fa957`. |
| Kraken venue symbol was fabricated | `XBT/USD` is the v1 spelling; v2 answers it `{"error":"Currency pair not supported"}`. Asserted in **three** green places — the registry, `marketdata::kraken`'s fixture, and a feed-handlers test *named after it* — all agreeing with each other and none with the venue. The fixture was hand-written: the exact legacy trap in CLAUDE.md. Now a verbatim live capture. |
| A crypto row could never show bid, ask and mid at once | Three separate replace-instead-of-merge sites (gateway conflator, snapshot's `else if`, web-ui's `fold`). The conflator one was worst: a quote and a mid inside one window meant the loser was *discarded, never sent*. |
| `strategy-controller` could not be built or updated | Absent from the Tiltfile since `6b57498` — never there. It ran on a node-local containerd layer, one `crictl rmi` from unrecoverable, and `tilt up` could not replace it, so R-BL6a's logging fix was committed but not in the cluster. Commit `a4dc727`. |
| CI never compiled the WASM client | Every gate ran web-ui's `default = ["server"]`, so the `web` feature's cfg paths had zero coverage and a client-only break could land on main green. Commit `e4bb78e`. |
| One crypto order in six rejected `stale_quote` | The risk engine gated on Alpaca's REST latest-quote alone. Measured: 30 samples over 90s produced **9 distinct timestamps**, median 6.6s, max 43.8s, **17% over the 30s gate** — while `lvc:quote:BTC-USD.X` held a 169ms quote from our own feed handlers. `submit::config` had predicted this and said to switch to the streaming cache "once slice G lands"; it landed and nobody switched. Commit `2db555a`. |
| A ConfigMap edit did not roll the pods | `disableNameSuffixHash: true` kept a fixed name, so a changed value left every Deployment spec byte-identical and Kubernetes rolled nothing — `kubectl get cm` showing the new value while every pod ran the old one, surviving a full `tilt ci`. Cost real time twice in one day. Commit `e3ed614`. |
| Kraken quotes reported zero vendor latency | `ts_event_ns` was unconditionally `ts_recv_ns`, on the documented belief that v2 ticker frames carry no timestamp. They all do. Identical event and receive times make latency compute as exactly zero, so the metric principle #5 says comes free was reporting a flat, confident lie. Commit `e3ed614`. |
| Controller-created runners could never start | `BOT_RUNTIME_IMAGE=capybara/bot-runtime:dev` resolved **nowhere** — not the registry, not any node, not Docker Hub — because Tilt rewrites image *fields*, not image *values* in env vars. Any runner the controller created would have gone straight to ImagePullBackOff. Latent only because the strategy registry is empty, which is also why R-BL6's "cluster-verified" covered nothing but an idle loop. The image is now copied from the live `bot-runtime` Deployment, which is self-correcting against Tilt's content-hashed tags. |

### Closed 2026-08-09

| Entry | Outcome |
|---|---|
| `R-BL6a` | The controller logs **every** pass, idle included, at `info` — `debug` was rejected because it is not emitted at the default filter, which would have left the ambiguity exactly where it was. A `strategy_controller_reconcile_passes_total` counter came with it: the existing gauge reads `0` both when all is reconciled and when the loop is dead, and a monotonic counter is what separates those. Verified against the k3d cluster over an empty registry — the precise state that had been silent for three days. Record: `docs/verification/2026-08-09-r-bl6a-and-w-bl6.md`. |
| `W-BL6` | **Operator decision: the quote table equals the registry.** The hand-maintained `[&str; 4]` is gone; `dashboard::instruments()` derives from the registry and `screens::trading` imports the same function, so no second list is left to drift. `CHARTED_INSTRUMENT` is explicit rather than `instruments()[0]`, because the derived list sorts by id and `[0]` would have silently re-pointed the chart at `AAPL.US`. Verified live: five rows including `SOXL.US`, plus a real paper order, account left flat. Same record. |

### Closed 2026-08-06, kept here only as a pointer

| Entry | Outcome |
|---|---|
| `B5-BL9` | Both halves. Ledger true-up + the alarm. |
| `R-BL6` | **Verified on the cluster 2026-08-09**: creates a runner per active strategy, idempotent, creates-only (survives deactivation), and refuses a non-DNS-1123 id without killing the loop. Record: `docs/verification/2026-08-09-r-bl6-controller-cluster.md`. |
| `R-BL7` | **Verified live 2026-08-09** through the browser: activate, deactivate, pointer transitions, both confirmations. Found and fixed a real defect — the panel was gated on `admin_available` (which folds in the submission arm) and hid a working control from a signed-in admin. Record: `docs/verification/2026-08-09-r-bl7-activation-ui.md`. |
| `B5-BL9a` | Un-attributable fees recorded account-wide, deliberately not allocated. |
| `B5-BL9b` | 68 of 68 fees reproduced. Tiers 2–8 closed as **unverifiable** at our volume, not verified. The "XRP anomaly" is **retracted** — it was our arithmetic. |
| `F-BL2` | Version selector shipped; the promotion-labelling half was already done by `F-BL5`. |
| `R-BL9` | Was never open — a duplicate entry read as open while the same id was marked FIXED elsewhere. |

## `F-2` — FIXED 2026-08-13 (`common::session`) — equity backtests traded on extended-hours bars

Moved here 2026-10-14 from the prose under the Open heading, where it had sat since it was fixed.

**`F-2` is FIXED (2026-08-13, `common::session`).** Equity bars outside
09:30–16:00 ET are now excluded from both halves, from a single definition:

- **Testing** — `marketdata_store::fetch_bars` takes a `Session`, and the
  filter runs in Rust rather than SQL specifically so there is only ever one
  definition to keep correct. `backtest_gate` derives it from the spec's own
  `universe.asset_class`; the factory's pre-gate backtest derives the same
  thing from the registry, because bars are fetched before a spec exists.
- **Trading** — `bot-runtime` drops out-of-session bars BEFORE the timeframe
  roller, so a pre-market minute never becomes part of an hourly bar the engine
  sees, and increments `bot_bars_outside_session_total`.

Eastern time comes from the tz database (`chrono-tz`), not a fixed offset: 09:30
ET is 13:30 UTC in summer and 14:30 in winter, and a hardcoded offset would
silently admit or drop an hour of bars for months at a time. Holidays and
half-days are explicitly NOT modelled — on a holiday no bars exist so filtering
removes nothing, and a half-day leaves a small visible residue that a
hand-rolled calendar would replace with silent wrongness.

Display paths (web-ui chart, mcp-server) and the `backtester` CLI keep
`Session::Any`; the CLI gained `--regular-hours` for reproducing a gate verdict.

**Every equity verdict recorded before this is void** — `soxs-*` and `msft-*`
results were computed on unfiltered bars.

**Original entry:**

| Id | What breaks | Reached by |
|---|---|---|
| `F-2` | Equity backtests trade on extended-hours bars. ~59% of a US equity's 1m bars are outside regular trading hours, nothing filters them, so a verdict is partly earned at prices live trading could not have transacted at. | Backfill any `us_equity` instrument and read `md_bars_1m` grouped by hour. |

**`F-2` — the backtest can trade at 5am.** `tools/backfill` stores whatever
Alpaca returns, and Alpaca's equity bars span pre-market (from 08:00 UTC / 4am
ET) through after-hours (to ~00:00 UTC / 8pm ET). For `MSFT.US`, of 199,008 1m
bars:

| UTC hour band | bars | session |
|---|---|---|
| 08:00–13:00 | ~56,300 | pre-market |
| 13:00–20:00 | ~89,200 | regular (13:30–20:00 in EDT) |
| 20:00–00:00 | ~45,000 | after-hours |

Only ~41% are regular-session. Grepping the backtest path for `rth`,
`session`, `market_open` or `calendar` returns nothing — `backtest_gate`,
`tools/backtester` and `spec_engine` consume every bar equally. So a spec can
open and close positions in thin pre-market books, and `timeframe::roll_up`
builds "hourly" bars from those minutes as readily as from liquid ones, which
also means an `sma_cross` lookback mixes the two.

Consequences, in order of how much they distort a verdict:

- **Executability.** Extended-hours equity fills are not a given; CLAUDE.md's
  legacy lessons already note equities "can sit unfilled outside RTH". The
  backtest assumes a fill wherever a bar exists.
- **Cost realism.** `PROMOTION_BACKTEST_SLIPPAGE_BPS` is one number. Pre-market
  spreads are far wider than regular-session ones, so a single slippage figure
  is wrong in one direction or the other for 59% of the bars.
- **Indicator distortion.** A 50-bar hourly SMA spans a mix of thin and liquid
  hours as if they were equivalent observations.

**This does not affect crypto**, which genuinely trades 24/7 — BTC/ETH bars
have no session to be outside of.

Not fixed here because the right shape needs a decision: filter to RTH in
`marketdata_store::fetch_bars` (simple, but silently changes every existing
equity verdict), carry a session flag on the bar row (honest, schema change),
or make it a spec-level choice (most flexible, most surface). Whichever is
chosen, **today's equity verdicts should be treated as provisional** —
`soxs-*` and `msft-*` results were all computed this way.

Adjacent, and recorded so it is not rediscovered: `metrics::sharpe` annualises
using the *average* bar interval across the equity curve, so for equities it
folds overnight and weekend gaps in as if they were bar intervals. Directionally
sane, not precise.

**Retracted while filing this:** an earlier claim in this session that MSFT
going from "3 trades in 30 days" to "0 trades in 365 days" was arithmetically
impossible and implied a bug. It was neither — those were two DIFFERENT specs.
`msft-open-recommendation` v1 is a single `sma_cross` 20/50 on `1h`; v2 is
`sma_cross` 20/50 AND 50/200 on `1d`, needing ~200 trading days of warm-up out
of ~250 and both crossovers true at once. Zero trades is the spec working as
written. Every cycle authors a fresh spec, so version-to-version trade counts
are not comparable unless the specs are read first.

---

## B5-BL9b — FIXED 2026-08-06 — the fee schedule now reproduces every real fee

Reference: `docs/reference/alpaca-fee-schedule.md`; code:
`services/core-api/src/submit/fees.rs`.

Every in-kind `CFEE` row on the account is reproduced **exactly** by
`fee = ceil(buy_qty × 0.0025, 9dp)` — `BTCUSD` 46/46, `ETHUSD` 1/1,
`XRPUSD` 21/21, **68 of 68**. Tier 1's 0.25% taker rate does not merely agree
with three round trips; it accounts for every in-kind fee the broker has ever
charged this account, to the last decimal place.

Two properties had to be measured, neither documented: **the fee rounds UP** at
9 places, and **the check must multiply, not divide** — dividing by 0.0025
amplifies 9th-place rounding by 400×.

### RETRACTED: the "XRP anomaly"

This entry previously reported `XRPUSD` as **0 of 21**, "systematic and
unexplained", and warned that adding XRP to the registry could let a mis-rated
fee into the ledger. **That was wrong and is withdrawn.** The rate was correct
throughout; the check divided instead of multiplying, and the amplified rounding
pushed every XRP row outside a `1e-9` tolerance. BTC rows survived only because
their quantities are small enough to hide it — which is exactly why the failure
looked like a property of XRP.

The tell was present and misread: every naive deviation sat *above* 0.25% and
never below. One-sided error is the signature of a **rounding rule**, not of a
different rate; it was attributed to a bad fee-to-fill pairing instead.

Nothing consumed the wrong conclusion — `fees.rs` is inert by design — so the
cost was two incorrect documents, both now corrected. **There is no XRP
tripwire.** Adding a crypto instrument to the registry needs no fee
investigation first.

### Closed as unverifiable, not verified

**Tiers 2–8 are pure transcription and will stay that way.** They need >100,000
USD of 30-day crypto volume, which single-operator size never reaches. Recorded
as a limit rather than left looking like unfinished work.

---

## R-BL6a — FIXED 2026-08-09 — a silent controller pass was indistinguishable from a dead one

**Fixed the same day it was filed.** The `if` is gone: `reconcile_once` logs
every pass at `info`, and `strategy_controller_reconcile_passes_total` counts
them. The "shape of a fix" below offered `debug` when idle — that was rejected on
implementation, because a `debug` line is not emitted at the default filter, so
the ambiguity would have survived in the only deployment that matters. Verified
against k3d over an empty registry:
`docs/verification/2026-08-09-r-bl6a-and-w-bl6.md`. Original entry follows.

Split out of `R-BL6` on 2026-08-09, during its cluster verification.

`reconcile_once` logs its completion only when there is something to report:

```rust
if !p.to_create.is_empty() || !p.refused.is_empty() { tracing::info!(…) }
```

So a pass over an empty registry is **completely silent**. During the
verification the controller had logged nothing but NTP warnings for three days
while sitting 1/1 Ready, which read exactly like a dead loop. It was not — the
registry was empty after a database reset on 2026-08-06 — but that took log
archaeology to establish, and the two states are indistinguishable from outside.

This is the same ambiguity the protective sweep was given a log line for on
2026-08-04: *"a sweep that examines a live unprotected position and decides to do
nothing must not look identical to a sweep with no work"*. It is also the exact
ambiguity the R-BL6 heartbeat removes for bot-runtime — the controller now has
the property it was built to give everything else.

**Shape of a fix:** log the pass unconditionally (at `debug` when idle, or
`info` with `active=0`), or expose a `last_reconcile_at` gauge. Cheap either way.

**Not urgent:** the controller demonstrably works; this is about being able to
tell that it still does without reading three days of logs.

---

## B5-BL9a — FIXED 2026-08-06 — recorded account-wide, deliberately not allocated

Code: migration `0014`, `submit/account_costs.rs`,
`reconcile/activities::activity_to_account_cost`, ingested by the same reconcile
pass that walks `CFEE` (now also `FEE`).

**The decision, which is a refusal rather than an omission:** nothing splits
these costs across strategies, and nothing should. Matching by nearest timestamp
is guessing; pro-rating by volume assumes a fee/volume relationship the batching
makes false. This repo's standing rule when an instrument cannot be resolved is
to skip rather than guess (`reconcile::activities`), and a strategy is no
different.

**The consequence, stated rather than hidden:** per-strategy realized P&L
remains slightly OPTIMISTIC, by whatever share of these costs that strategy
caused. Recording them account-wide makes the size of that optimism visible
instead of unknown — the honest improvement available without inventing an
allocation.

Sign is preserved rather than `abs()`'d, so a rebate can never be recorded as a
charge. A zero fee is recorded, not skipped: the broker saying "zero" is
information, and dropping it would make "charged nothing" and "never told us"
identical. The vendor's prose is retained because it is the only link back to
what caused a charge.

<details><summary>Original B5-BL9a</summary>



Split out of `B5-BL9` on 2026-08-06 rather than left inside an entry now marked
FIXED. This file's header exists because a live gap once sat inside a `FIXED`
entry (`R-BL2`) and went uncounted in a status audit.

`B5-BL9` corrected the **in-kind** crypto fee, because Alpaca names it: a `CFEE`
row carrying `symbol` and a signed `qty`. Two other real costs are still
invisible to FIFO attribution, and neither can be attributed from its own
record:

| Activity | Carries | Why it is hard |
|---|---|---|
| `CFEE` `"Coin Pair Transaction Fee (USD)"` | `net_amount` (e.g. `-0.04`) | **No `symbol` field at all.** The cash fee on the crypto sell. |
| `FEE` (`TAF`, `CAT`, `REG`) | `net_amount`, a prose `description` | Account-level equity fees, often batched across several trades. |

Measured 2026-08-06: 34 of 81 CFEE rows in the account's history are this
symbol-less cash leg, alongside 11 equity `FEE` rows.

Both are genuine drags on strategy P&L, so leaving them out means the
leaderboard still overstates net performance — just less than before. The
blocker is attribution, not plumbing: matching by timestamp against nearby
fills is guessing, and this repo's rule is to skip rather than guess when an
instrument cannot be resolved. A design would need either an account-level cost
bucket that is deliberately *not* per-strategy, or a defensible allocation rule
stated as such.

**Not urgent:** the in-kind leg was the one corrupting `net_position` and
therefore order sizing. These only affect reported P&L.

</details>

---

## B5-BL9 — FIXED 2026-08-06 (both halves)

**Operator decisions (2026-08-06):**

| Decision | Choice |
|---|---|
| Where to fix | **Both**: the alarm's inference AND the ledger dust that triggers it |
| An unconfirmable broker read | **A distinct third state**, neither safe nor unprotected |

### DONE — the alarm (`197f0cf`, `c5fab02`)

`fold_panic` filed any close error under `unprotected`, so ledger dust the
broker never held raised the screen's loudest alarm on every fee-shaved crypto
round trip. Three states now:

| state | meaning |
|---|---|
| `unprotected` | broker truth says a position really is there |
| `confirmed_flat` | close failed; a **successful** read says the broker holds nothing |
| `unconfirmed` | close failed **and** the confirming read failed — genuinely unknown |

`panic_report::{confirm_against_broker, mark_unconfirmable}` are pure and
mutation-tested; the wire and `sweep_banner_state` carry all three.

**Two constraints that must not be undone by a later "simplification":**

1. **Never narrow the alarm on the error string.** Measured live 2026-08-05: a
   resting crypto stop drives `qty_available` to zero, so `nothing closeable`
   ALSO describes a real position something is holding. Only a position read
   separates those, which is why `confirm_against_broker` takes broker state.
2. **An unconfirmable read is never safe.** `unconfirmed` is named explicitly in
   `sweep_banner_state` rather than left to the `errors` clause — today every
   unconfirmed id happens to carry a `flatten` error, and relying on that
   coincidence means an unrelated change could render "we could not check" as a
   green Clean sweep. That is the B5 Critical.

### FIXED 2026-08-06 — the ledger true-up

Record: `docs/verification/2026-08-06-b5-bl9-ledger-true-up.md`. Design and
plan: `docs/superpowers/{specs,plans}/2026-08-06-b5-bl9-ledger-true-up*.md`.

**The classification problem this entry described largely dissolved on
measurement, and the proposed magnitude bound was deliberately NOT built.**
Alpaca does not merely cause the divergence, it reports it — a `CFEE` activity
carrying the signed in-kind quantity, the fill price, the (slashless) symbol and
a stable id. Fee dust is therefore identified **by name, not by magnitude**, so
there is no threshold for a real divergence to hide under — which was this
entry's own stated worry about getting the bound wrong. Whatever still diverges
after every CFEE row is applied is a genuine disagreement, and that is the loud
case.

Measured against paper, not read from docs: the shave is exactly **0.25% in
kind on the buy**, every time (`0.0002`→`0.0001995`, `0.000306621`→`0.000305854`,
`0.0005`→`0.00049875`).

| Piece | Where |
|---|---|
| `position_adjustments`, keyed by `broker_activity_id` | migration `0012` — idempotent re-ingest by CONSTRAINT, not by care |
| CFEE → adjustment, pure | `reconcile/activities.rs` |
| Ingest on the reconcile loop | `reconcile/sweep.rs::ingest_adjustments` |
| The actual fix | `submit/db.rs` — both net-position queries fold the table in, correcting all five consumers atomically |
| Fee as a real cost | `leaderboard.rs` + `fifo.rs` — `FillSource::FeeInKind`, priced at ZERO so the fee lands on whoever opened the lot |
| Residual divergence, no tolerance | `reconcile/sweep.rs::report_divergence` |

**Two traps worth not re-breaking.** `FeeInKind` is deliberately **not**
`is_synthetic()` — that predicate means "moved no money and touched no broker",
and this fill did both; sweeping it in with `Handover` would silently drop a real
cost. And the FIFO correction is priced at **zero**, not at the CFEE's own
price: pricing it at the fill price closes the lot at breakeven and makes the
cost vanish, which looks right and reports nothing. Both are mutation-tested.

**Still open on this, recorded honestly:** no fresh trade was placed — the live
run ingests the account's *existing* 81-row CFEE history (47 in-kind kept, 34
cash legs skipped, re-ingest inserted 0). The full loop, trade → fee posts hours
later → ledger goes exactly flat, was not observed end to end, and the
`sweep.rs::run` call site that invokes both new passes has no test. See the
record's "NOT proven" section.

---

## R-BL6 — FIXED: decided 2026-08-05, built 2026-08-06, cluster-verified 2026-08-09

The pointer selects which VERSION of a strategy runs, never *whether* the
strategy runs. A pod that does not exist cannot poll a pointer, so a strategy
can be `approved` + `active` in the registry with nothing running — and today
nothing anywhere notices. That silence is the actual defect; writing the YAML
by hand is merely inconvenient.

Already binding from `R-BL5`, not reopened: Deployment-per-strategy is the unit
(bot-runtime is one-spec-per-process), restart rather than hot-reload, and
deactivate means exit the process and leave the position open (safe because
protection is broker-held).

**Operator decisions (2026-08-05):**

| Decision | Choice |
|---|---|
| How a Deployment comes to exist | **A controller**, built same day (see below). |
| A strategy with no active version | Its pod **stays running, idle**. |
| What the alarm must catch | Never-deployed **and** a pod that died. |
| Where it surfaces | Metric, web UI, **and** a core-api endpoint. |

**On the controller-vs-manual question.** An earlier version of this entry
recorded "manual, no controller" — that overstated a preference for
manual-plus-alarm into a rejection of the controller, which the operator had
not made. The controller is the decision; `services/strategy-controller` was
built on 2026-08-05.

The alarm is *not* superseded by it. With a controller, `strategies_active_
without_runner` becomes a check **on the controller itself** — if reconciliation
is failing, that gauge is how you find out, and a controller nobody is watching
is just a new way to be silently broken.

### The controller, as built (2026-08-05)

`services/strategy-controller` — the workspace's **first privileged component**.
Everything else runs with no Kubernetes API access at all, so its RBAC
(`deploy/k8s/base/rbac.yaml`, the repo's first) is the whole of the platform's
blast radius against the cluster API.

Three safety rules, each enforced rather than merely intended:

1. **Creates only, never deletes.** There is no delete call in the code *and* no
   `delete` verb in the RBAC — two independent enforcements, because one of them
   is a line of code somebody can change. A Deployment it could delete may be
   running a bot holding an open position; deleting it removes the process that
   would act on that position while the position survives at the broker.
2. **Only touches what it owns.** Managed Deployments carry
   `app.kubernetes.io/managed-by: strategy-controller`, and the list is filtered
   server-side on it. The hand-written `bot-runtime` Deployment has no such
   label and stays entirely outside the loop — adopting the controller does not
   silently seize pods a human configured.
3. **Refuses an unsafe name, never mangles one.** Strategy ids are arbitrary
   registry text; Kubernetes names are DNS-1123 labels. Sanitizing maps `a_b`,
   `a.b` and `a b` all onto `a-b`, so two strategies would share one Deployment
   and one would silently never run. Refusing is loud, and logged every pass.

Rule 3 is the same shape as every defect this week: the alternative fails
silently while looking healthy.

**Was "Still to do": the liveness heartbeat below, and verification on a real
cluster — the controller has never been run against k3d.** Both are DONE:
the heartbeat landed 2026-08-06 (`0c3bfa1`, step 1/2 below) and the cluster
verification on 2026-08-09
(`docs/verification/2026-08-09-r-bl6-controller-cluster.md`, k3d
`k3d-capybara`, controller 1/1 Running). Corrected 2026-10-01.

### The work this implies

Catching a *died* pod, not just a never-deployed one, is what sets the shape.
core-api has no k8s API access by design, so it can only know what bot-runtime
tells it — which means a **periodic liveness heartbeat**, and one that reports
even while idle. With idle pods staying up, "no row" would otherwise mean both
"never deployed" and "deployed and correctly dormant"; the heartbeat is what
separates them.

**Do not overload `report_running_version` to do this.** That call exists for
handover accounting: it fires once per version change and carries position
marks so P&L attribution is right (`R-BL5` slice 4). Making it periodic would
re-stamp marks on every beat and corrupt the attribution it exists to protect.
The heartbeat is a separate, cheap, mark-free write.

1. **bot-runtime** — periodic heartbeat (id, running version or *none*, ts),
   emitted whether active or idle. The first-bar handover report stays exactly
   as it is.
2. **core-api** — drift query (an active version with no recent heartbeat) on
   an admin/status endpoint, plus a gauge in the `protective_stops_pending`
   spirit.
3. **web-ui** — a banner in the spirit of `components::unresolved_keys`.

Open implementation details, to settle with a sensible default rather than
another round of questions: the heartbeat interval and the staleness threshold
that trips the alarm. The threshold must be a comfortable multiple of the
interval, or a slow pod trips a false alarm — and a drift alarm nobody trusts is
worse than none, because it trains you to ignore it.

### Progress 2026-08-06 — steps 1 and 2 DONE (`0c3bfa1`)

Defaults settled: beat every **30s** (`HEARTBEAT_SECS`), alarm after **180s**
(`STRATEGY_HEARTBEAT_STALE_SECS`) — six missed beats, deliberately generous.

| Piece | Where |
|---|---|
| `strategy_heartbeats` table | migration `0013` |
| Beat + drift classification | `core-api/src/strategy_registry/heartbeat.rs` |
| `POST /strategies/{id}/heartbeat`, `GET /strategies/drift` | `strategy_registry/http.rs` |
| Periodic beat, active **and idle** | `bot-runtime/src/heartbeat.rs`, spawned in `main.rs` |

Three drift kinds kept distinct rather than collapsed: `never_deployed`,
`stale`, `wrong_version`. Staleness is decided **before** the version
comparison — if the beat is old, what it said is not evidence, and reporting
`wrong_version` for a dead pod would send an operator to redeploy a version
when the pod is gone.

Staleness measures the **server's** receipt time, never the bot's `ts_ns`: a
pod with a frozen clock must not be able to report itself perpetually fresh.

The drift query enumerates from the **pointer**, not from heartbeats.
Mutation-confirmed — switching that `LEFT JOIN` to a `JOIN` makes the
never-deployed case silently vanish, which is exactly the defect it exists to
catch. A failed drift read returns 500, never an empty list.

**Step 3 is DONE too** (`0822432`): `components::strategy_drift::DriftBanner`,
rendered on `/factory` from the drift fetch rather than from a strategy row — a
never-deployed strategy has no row to hang a warning on. A failed read renders
"could not check … it is unknown", never silence.

**R-BL6 is CLOSED.** The last item — **cluster verification of the
controller**, which is what the entry was originally filed for — was done on
2026-08-09: `docs/verification/2026-08-09-r-bl6-controller-cluster.md` records
a runner created per active strategy, idempotently, creates-only (it survives
deactivation), and a non-DNS-1123 id refused without killing the loop. The
index above has said so since that day.

**This paragraph claimed otherwise until 2026-09-30** — it read "Still open on
R-BL6 — one thing", naming two hazards (`core-api` in k3d pinned to a
hand-built image, and the image needing a rebuild for `0012`–`0014`) that are
both long retired. That is the second time in this file a stale "still open"
line has outlived its fix (see the R-BL2 note at the top, and the five-week
case below). The index and the entry body are two places to write the same
fact, and only one of them gets updated; when they disagree, **the
verification record in `docs/verification/` is the tiebreak**, because it is
the only one of the three that is evidence rather than a summary.

---

## Crypto protective stops (R-BL9, R-BL10, R-BL11) — FIXED

All three closed 2026-08-04 and proven live against Alpaca paper. Full record:
`docs/verification/2026-08-04-r-bl9-protective-stop.md`.

Alpaca refuses an attached bracket on a crypto order and refuses a plain `stop`,
so the only broker-held crypto stop is a standalone `stop_limit` placed AFTER
the fill. That split "protected" into two moments, and these three entries are
the gap between them.

| Entry | Resolution |
|---|---|
| `R-BL9` | The entry records its intended stop level; a fill trigger on the OMS consume loop places the real order, and a sweep in the reconcile loop catches anything the trigger missed. Both funnel into one `submit::protect::protect_one`. |
| `R-BL10` | The exit cancels BEFORE it closes for post-fill-protected instruments — a resting crypto stop reserves the whole position, so closing first finds nothing to sell. Equity keeps close-then-cancel: an attached bracket reserves nothing and protects until the close lands. **Crypto bots now boot.** |
| `R-BL11` | Cancelling a protective order clears `protective_order_id` *and* bumps `protective_attempt`, re-arming the sweep on a fresh broker key. |

**The trap most likely to be re-broken.** Alpaca reserves a `client_order_id`
against the account's entire order history, cancelled orders included — so a
derived protective key is single-use. Re-arming without bumping the attempt
produced a re-placement the broker refused as a duplicate, and the
crash-recovery lookup then resolved the *cancelled* order and recorded it as
live protection: the ledger read "protected" with nothing resting at the broker.
Two guards, both required — the key is `{entry}-prot-{attempt}`, and
`order_id_by_client_order_id` returns only an order with a **live** status.

Four defects here were found *only* against the live broker, invisible to a
green workspace, clean clippy, and real-Postgres DB tests. Two of them made an
unprotected position look like a healthy system.

---

## Order path — idempotency key lifecycle (SP3 Branch 4)

Background: a close's `client_order_id` is minted client-side at arm time so a
retry after an ambiguous outcome replays the *same* key and hits core-api's
`ON CONFLICT (client_order_id) DO NOTHING` dedup. Finding **B4-C1** is what
happens when that fails on a SHORT: `close::closeable_side_qty` leaves a cover
unclamped by `qty_available` and sizes from the ledger, which does not move
until the cover *fills*, so two covers each buy the full short and the position
ends up **long by the same size with no protective legs**. The risk engine does
not catch it — its only net-position rule blocks a *sell* below zero
(`risk/validate.rs`), not a *buy* above zero.

**B4-C1 itself is FIXED as of 2026-08-05** — reproduced live (it flipped a real
AAPL short to LONG), then fixed at the source: `closeable_side_qty` now clamps a
short cover to `min(abs(ledger), abs(qty_available))`, so a stale ledger can no
longer size an order against a position the broker has already released. Record:
`docs/verification/2026-08-05-b4c1-double-close-short.md`. `T-BL2`, which
tracked proving it, is closed with it.

Worth keeping in view: one of the 380 green unit tests
(`short_ledger_covers_with_buy_of_abs_ledger_unclamped_by_available`) **asserted
the bug as intended behaviour**, and the obvious test — two *concurrent* closes
— does not reproduce it, because Alpaca blocks that case itself. The hazard only
appears once close #1 has FILLED.

Four doors onto that finding were found and closed during Branch 4. These are
the ones left open.

### B4-BL1 / B4-BL2 / B4-BL3 / B4-BL4 — FIXED — the key's lifetime was the arm's lifetime

Four entries, one refactor, closed together on 2026-08-02 because they were
four descriptions of a single sentence: the close's `client_order_id` lived on
the `Armed` snapshot inside the panel's one `ActionPhase`, so **anything that
replaced or cleared the phase destroyed a key the broker might still be
holding** — arming another row or the other action (BL1), a reload or a second
tab (BL2), pressing Cancel (BL3) — and the row-scoped surfaces that warned
about it vanished when the row did, which is exactly what a close that *landed*
causes (BL4).

The key now lives in `services/web-ui/src/trading/live_keys.rs`, keyed by
`(instrument_id, action)`, persisted to `localStorage`, session-tagged, and
held beside the phase in `ActionState`. `Armed::key_may_be_live` is **deleted**:
liveness is membership in the store, so there is one source of truth and a
snapshot cannot disagree with it. BL4's warning is
`components::unresolved_keys`, a banner rendered from the store above the
table, which reads no rows at all.

Persistence adds a hazard the transient version did not have — a *stale* key
would dedup a genuinely new close into a no-op, the mirror of B4-C1 — answered
by that banner being unconditionally visible plus one explicit
`action::resolve_key` control, the only path that drops a key without an answer
from the far side.

Verified live paper end to end, including a genuine ambiguity staged with a
fault-injecting proxy (the precondition no previous B4 run could reach), with
the real close landing at the wire under the key minted before a reload, an
other-action arm and a disarm: `docs/verification/2026-08-02-close-key-lifecycle-live-paper.md`.
Two defects in the new code were found by that run and fixed in it.

**Closed 2026-08-05:** `T-BL2` — B4-C1's hazard was reproduced end to end with
a filled AAPL short (it flipped the position LONG) and then fixed at the source.
See `docs/verification/2026-08-05-b4c1-double-close-short.md`.

### B4-BL5 — FIXED — a pre-dedup terminal on a *replay* cleared a flag the original ambiguity set

If a replay is answered `session_expired` / `forbidden` / `unavailable` — all
`Fate::Known`, produced by core-api *before* the dedup lookup — `settle` clears
`key_may_be_live`. A 401 on a retry is not evidence about the original send.
A proper fix needs a fourth `Fate` and a change to every mapper.

---

## Order path — display and copy (SP3 Branch 4)

### B4-BL6 — FIXED — a failed ledger fetch rendered as `LEDGER QTY 0`, not "unknown"

Observed live. Safe (the confirm-time re-read fails closed), but *"we couldn't
ask"* looks identical to *"you hold nothing"*, which is the exact
category-error the positions panel's three-number design exists to avoid.

### B4-BL7 — FIXED (unit-tested only) — the outcome that means the guard worked was labelled "Needs attention"

`SubmitOutcome::Duplicate` maps to `ActionOutcome::Attention`, so a successful
dedup — the entire protection this branch was built for — reads as
`Needs attention (duplicate)`.

### B4-BL8 — FIXED — `Attention` and `Failed` rendered visually identical

One `text-xs text-slate-700` cell for both; only the label prefix differs. So
"success with a note" and "failed" read the same at a glance. Blunts B4-BL7
further.

---

## Admin panic screen (SP3 Branch 5)

Filed from the Task 4 review and the live paper run
(`docs/verification/2026-07-31-sp3-b5-live-paper.md`). The screen itself
shipped and verified; these are the gaps it shipped with.

### B5-BL1 — FIXED — a reload or navigation mid-sweep destroyed the unprotected report

**Reached by:** an operator fires the sweep and then reloads, or navigates away
from `/admin/panic` and back, before or shortly after it settles.
`PanicPhase` is a plain `use_signal(PanicPhase::default)` owned by the
`AdminPanic` route component (`services/web-ui/src/screens/admin_panic.rs`).
A remount tears that scope down and starts at `Idle`, with **nothing on screen
to say a sweep ever ran**.

**Why that is worse here than anywhere else:** this app has no other surface
that shows `unprotected`. It exists only in core-api's `admin_actions` row,
unreachable without querying the database directly. So an F5 at the wrong
moment turns "these positions may have no stop" into a blank screen — the exact
"reads as nothing happened" failure the screen's own brief bans for
`Unreadable`/`Unreachable`, reached through a different door.

**The partial mitigation is unsignposted.** If the sweep is genuinely still
running server-side, a re-fire is answered 409 and renders `AlreadyRunning`, so
a reload *during* a sweep cannot silently start a second one. But if the sweep
already finished, a re-fire is simply a brand-new sweep, and nothing tells the
operator "you just reloaded — check `admin_actions` for the last report before
firing again."

**Why deferred:** persisting a live attempt id and report is its own design
question (scope, expiry, cross-tab ownership, and how long a stale report is
still trustworthy to display). `RequireAuth` is a better home — it is the
layout wrapping every protected route and is not remounted by navigating
between them, so a `provide_context` there would survive route changes though
not a full reload. Not a patch. The code comment at the `use_signal` site
describes this accurately; it is not a hidden gap, just an open one.

### B5-BL2 — FIXED — first-paint red flash before `admin_available` resolves

`AdminPanic` fails **closed**, so `None` (capabilities still loading) renders
the same red "Admin access is required … Nothing here is armed" alert as an
actual refusal. For a legitimate admin that alert is briefly wrong. The
fail-closed posture is correct and must not be relaxed — the fix is a distinct
loading state, not a change of default. **Not observed in the live run** (the
capabilities fetch resolved fast against a local core-api), so this is
review-derived and unobserved rather than disproven.

### B5-BL3 — FIXED — two `GET /capabilities` per render of the screen

Confirmed at the wire during the live run: `dx serve`'s log shows
`/api/capabilities` twice, ~20 ms apart, on every mount. The screen's own
`use_resource(api::capabilities)` and `NavHeader`'s are independent. Harmless
today (a cheap authenticated read), but it is the shape that turns into a
request storm the moment either gains a restart trigger. A shared context
resolves it.

### B5-BL4 — FIXED — the alert sat below the fire-button card

Render order within the report is correct (`unprotected` → `errors` →
`flattened`/`canceled`), but the whole report block sits *below* the heading,
the warning paragraph, and the phrase/fire card — roughly 480 px down in the
live run. On a short viewport the operator must scroll to reach the one thing
this screen exists to show, immediately after the most stressful click in the
application.

### B5-BL5 — FIXED — five outcome variants had never been rendered

`SessionExpired`, `Forbidden`, `Unavailable`, `Unreadable` and `Unreachable`
are unit-tested at the classifier and copy level but were not displayed by any
live run. Related: `admin_panic`'s server-fn proxy has only the origin-guard
test — its 200/500/409/401/403/404 routing and the transport-`Err` branch have
no automated coverage (this matches the existing `place_order` /
`close_position` / `cancel_orders` convention, so it is a shared gap, not a
regression). See also `T-BL1`.

---

### B5-BL1a — FIXED — signpost that the screen shows only *this page's* sweep

Copy only; independent of B5-BL1's persistence design, and worth doing first
because it needs no decision. The `Idle` screen says nothing about the fact
that it only ever displays a sweep fired from this page, and the in-flight
banner does not warn against navigating away while the nav links sit live
above it. A few lines each.

### B5-BL6 — FIXED (doc) — retire or redirect `PanicReport::has_unprotected`; its doc still names it the screen's lead

**Corrected 2026-10-01: the prescribed rewrite has been DONE.** The quoted
doc string no longer exists — `grep -rn "This is what the screen leads with"
services/ crates/` returns nothing. `services/web-ui/src/admin/panic.rs` now
reads "The screen leads with `screens::admin_panic::sweep_banner_state`… Any
new consumer wanting 'is this sweep safe?' must use that, not this." The body
below described the defect as live for weeks after it was fixed.

<details><summary>Original B5-BL6 report (defect since fixed)</summary>

`services/web-ui/src/admin/panic.rs` documents it as *"Whether anything may be
sitting unprotected. **This is what the screen leads with.**"* That is no
longer true — the screen leads with `sweep_banner_state`, and
`has_unprotected` is the exact API whose use produced the shipped-then-fixed
false "Clean sweep" banner. Its only remaining call sites are its own tests.

**Why it matters:** a maintainer adding a second consumer will read that doc,
use the function, and reintroduce the Critical with every test still green.
Either delete it, or rewrite the doc to say what it is *not* sufficient for.

</details>

### B5-BL7 — FIXED — the Clean-sweep copy claimed "fully closed" on a core-api contract web-ui neither states nor tests

`screens/admin_panic.rs`'s `Clean` banner says *"Every position this sweep
touched still has its broker-held stop, or **was fully closed**."* That is
sound today — but only because `panic_all` takes a **second** broker-truth read
after the mop-up and folds it through `apply_naked_positions`
(`core-api/src/admin/panic.rs`), which is what makes `unprotected: []` mean "no
open broker position beyond dust" rather than "every close was submitted".

Nothing on the screen and no test in web-ui records that dependency. Remove
that second read and this copy silently becomes a false safety claim. Two
smaller wrinkles ride along: the claim is true only *beyond dust* (a residual
inside `naked_residual_shortfall`'s tolerance is not named in `unprotected` and
its stops were cancelled), and it sits directly above a section stating the
opposite about the same sweep ("submission status, not proof of a fill").

### B5-BL8 — FIXED — three small accuracy fixes in the panic surface

Grouped because each is one line:
- `ErrorItem`'s doc enumerates the scopes as `cancel`/`flatten`/
  `flatten_shortfall`/`panic_task`, stated as exhaustive. core-api emits a
  fifth, `broker_unreconciled`. Non-functional (scope is interpolated
  verbatim), but the list is wrong and was already wrong when the plan was
  written.
- The in-flight banner says a second click "will be refused with 409"
  unconditionally. True while the sweep runs — it is a detached task holding an
  RAII guard, so a client disconnect does not release it — but false once the
  task ends: in the response-transit window, a reload-and-re-fire starts a
  genuine second sweep. The code comment already says this correctly; only the
  rendered copy overstates.
- `confirm.rs`'s `a_near_miss_does_not_match` covers leading/trailing space and
  case folding but has no `"\n"` case — the one near-miss the live run had to
  explain from DOM behaviour. One assertion pins strictness at the function
  level so nobody re-derives it. (The explanation held: `<input type=text>`
  strips CR/LF before any handler sees the value, and `phrase_matches` is plain
  byte equality either way.)

---

## Testing infrastructure

### T-BL1 — FIXED (harness + the order-path properties) — nothing rendered an rsx tree in any test

Every UI safety property on the order path — confirm-row gating, the armed
snapshot being displayed rather than the live cell, no auto-dismiss, per-row
keys, `can_act` conditional render, the retry control's wiring — is
**review-verified only**. Live paper runs have driven these through a real
browser, but no automated test protects them from the next edit. This is the
single largest coverage gap in the web UI.

### T-BL2 — CLOSED 2026-08-05 with B4-C1 — the SHORT path was exercised live (see `docs/verification/2026-08-05-b4c1-double-close-short.md`)

**The previous version of this entry was wrong, and it was wrong in the
direction that stops work happening.** It said "the account cannot open a short
(403 `40310000`)" and CLAUDE.md told every verification report to repeat it. It
also flagged an "unresolved contradiction" — `GET /v2/account` reporting
`shorting_enabled: true` while short opens 403'd — and then trusted the 403
over the account flag rather than resolving it.

Resolved 2026-08-02 (`docs/verification/2026-08-02-shorting-is-enabled.md`).
There was no contradiction: **`shorting_enabled` was telling the truth.**

- Account: `shorting_enabled: true`, `no_shorting: false`, margin multiplier 4,
  `ACTIVE`, not blocked.
- `GET /v2/assets/SOXL` → **`shortable: false`, `easy_to_borrow: false`**; every
  crypto pair likewise (`BTC/USD`: `class=crypto, shortable=false,
  marginable=false`). Shortability is **per asset**, and crypto genuinely
  cannot be shorted at Alpaca — the one part of the old entry that survives.
- `GET /v2/assets/AAPL` and `SPY` → `shortable: true, easy_to_borrow: true`.
- A real short-open (`AAPL`, `qty 1`, `sell`, `market`, `day`) was **accepted**
  (HTTP 200, `status: accepted`), then cancelled; account left flat.

**The original 403 was recorded against `AAPL`, which is shortable, so it is
NOT explained by asset-level shortability and it does not reproduce.** Either
the account setting changed since 2026-07-23, or that attempt ran against
different credentials (the `mcp__alpaca__*` connector is a different account
from the `.env` paper credentials). The order history cannot settle it: a
submission Alpaca 403s never becomes an order record. Recorded as unexplained
rather than closed with a tidy story that fits `SOXL` and not `AAPL`.

**Superseded 2026-08-05 — nothing here is open.** This paragraph used to say
B4-C1 had never been exercised end to end. It was, three days later, during
RTH on a filled `AAPL` short: reproduced (it flipped the short to LONG), fixed
at the source in `closeable_side_qty`, and re-run on the fixed binary —
`close #2 -> "nothing closeable"`, broker FLAT, no long opened. Record:
`docs/verification/2026-08-05-b4c1-double-close-short.md`. Kept because this
stale "still open" line outlived the fix by five weeks and sent a 2026-09-10
session looking for market hours to do finished work.

### T-BL3 — FIXED — no axum-level test for the optional close body

`CloseRequest`'s three tests exercise `serde_json::from_str`, not the
extractor. The no-`Content-Type` path (the legacy React client) is covered only
by live curl. A `TestServer`/tower harness would close this and several
neighbours.

**Open question raised by SP5, deliberately not acted on.** That tolerance
exists for one named caller — `web/src/api/orders.ts:25`, which sent no body
and no `Content-Type` (`git show be6220a:web/src/api/orders.ts`). SP5 deleted
`web/` (commit `efcb3e0`), and the two callers that remain both send a body
with a JSON content type: `services/web-ui/src/api.rs::close_position` posts
`{"client_order_id": ...}` through `forward_post_json_csrf`, and
`services/mcp-server/src/server.rs` posts `{}`. **So the no-`Content-Type`
branch may now have no caller at all.**

**No code was changed, and none should be until this is answered**, because
"web-ui and mcp-server are the only callers" is an assumption about a public
HTTP route, not a fact the compiler can check — anything holding a bearer
token or a session can call `POST /positions/{id}/close`, including curl in a
runbook. The question to settle is whether the route's *contract* is "body
optional" or whether that was only ever an accommodation for a client that no
longer exists. Answering it needs the extractor-level test this entry already
asks for: pin the current behaviour first, then decide whether to keep or
tighten it. Tightening without that test would turn an untested tolerance into
an untested rejection.

### T-BL4 — FIXED — `ws/socket.rs`'s connection lifecycle had no test anywhere, and the only test that ever covered it was deleted with `web/`

`services/web-ui/src/ws/socket.rs` contains three behaviours with no automated
coverage in any language:

- **subscribe-on-open** — `run_connection` sends `subscribe_json(instruments)`
  once, immediately after `WebSocket::open` succeeds and *before* `Status::Open`
  is published. Nothing pins that ordering, or that it happens exactly once.
- **reconnect-and-resubscribe** — `use_gateway`'s loop re-enters
  `run_connection` after a drop, which re-subscribes because subscription lives
  inside the connection. Nothing pins that a reconnect re-subscribes rather
  than silently reattaching to nothing, and nothing pins the backoff/attempt
  bookkeeping (the counter resets only after a connection that reached `Open`,
  so a run of pre-open failures still backs off — a real, deliberate subtlety
  in `use_gateway`).
- **teardown suppresses reconnect** — the Dioxus analogue of React's `stop()`.
  There is no explicit stop here: the reconnect loop runs forever and is
  expected to die with the component's scope when `spawn`'s task is dropped on
  unmount. That is an *assumption about Dioxus's task ownership*, and it is the
  one that produces a leaked, endlessly-reconnecting socket if it is ever
  wrong. Nothing asserts it.

**Why this is filed now specifically.** `web/src/ws/GatewayClient.test.ts`
(`git show be6220a:web/src/ws/GatewayClient.test.ts`) was the only test of
these three behaviours **anywhere in this repository**, and SP5 deleted it with
the rest of `web/` (commit `efcb3e0`). The Dioxus port never had an equivalent
— `socket.rs`'s own header says "Not unit-tested (I/O shell); exercised live",
which was an accurate description of the intent and is now the whole story. The
pure layer underneath it (`ws/protocol.rs`: parse, fold, backoff, the subscribe
and ping frames) *is* well tested; the gap is precisely the wiring, which is
where an ordering or lifetime mistake actually lives.

**Shape of a fix:** the I/O shell is not unit-testable as written, so this
needs either a seam (make `run_connection` generic over a
`Sink`+`Stream` pair so a mock socket can drive it) or a `wasm-bindgen-test`
against a real local WS server. The seam is the cheaper of the two and would
cover all three behaviours.

### T-BL5 — FIXED — `RequireAuth`'s `use_effect` was untested, and its own comment documents the bug it was written to fix

`services/web-ui/src/auth.rs`'s two tests cover `redirect_if_anon`, a pure
one-line predicate. The component's actual redirect machinery — the
`use_effect` at `auth.rs:57` — has none.

**That effect is not boilerplate; it is a fix.** Its comment records that the
hook used to sit inside the `if redirect_if_anon(...)` block and captured a
plain `bool` computed outside the closure, which Dioxus cannot track, so an
anon → authed → anon sequence would leave the stale first-run body in place and
never re-fire the redirect. The fix was to make it unconditional and read
`user_resource()` *inside* the closure so it is a tracked signal read.

**A staleness bug that a comment describes and no test pins will come back.**
Both the "unconditional" and the "read inside the closure" halves are the kind
of thing an ordinary refactor undoes without any test going red — and the
failure mode is a session that has expired still rendering protected content.
Related to T-BL1 (nothing renders an rsx tree in any test); this is the
highest-value single instance of that gap, because it is the guard in front of
every screen.

### T-BL6 — FIXED — `screens/login.rs` had zero tests

`services/web-ui/src/screens/login.rs` (118 lines) is the only way into the
application and contains no `#[cfg(test)]` module at all. Untested: that the
three `login(...)` outcomes map to the right result (`Ok(true)` → push
`Route::Leaderboard`, `Ok(false)` → "Invalid username, password, or code.",
`Err(_)` → "Could not reach the server."), that `submitting` is cleared on
every one of those paths, and that the submit button is disabled while a
request is in flight.

**The most important untested thing here is a security invariant, not copy.**
`evt.prevent_default()` must be the handler's **first statement and must
precede the first `.await`** — its own comment explains why: Dioxus 0.7.9 polls
an async handler once synchronously, and only that first slice can still cancel
the browser's default action, so moving or reordering that line makes the form
natively submit as a GET and puts the **password and TOTP code in the address
bar, browser history, and every access log in front of web-ui**. The rsx
`prevent_default` attribute is a deprecated no-op in 0.7.9, so this call is the
only thing standing between the operator's password and the URL bar. It is
protected by a comment and nothing else.

**Why it stayed at zero:** it is rsx-shaped, so it runs into T-BL1's "nothing
renders an rsx tree in any test" wall like everything else. Called out
separately because of the invariant above, and because it is the one screen
whose failure cannot be routed around.

### T-BL7 — FIXED — `use_csrf_token`'s error path was untested

`services/web-ui/src/csrf.rs::use_csrf_token` collapses three distinct states
into `None`: still loading, fetch failed, and no token exists in this
deployment (`AUTH_ENABLED=false`, where `/auth/csrf` is not mounted at all).
That collapse is deliberate and its doc comment explains it at length —
Settled decision 5, that a consumer must **not** hard-disable submission on
`None`, because doing so would leave mutating controls permanently dead in
every auth-disabled deployment.

The file had **no test module**. So the settled decision was enforced by prose
alone, and `token().and_then(|r| r.ok())` — the line that turns a fetch `Err`
into the same `None` as "still loading" — had nothing asserting it. A future
edit that distinguishes the error case (an entirely reasonable-looking
improvement) silently violates the settled decision, and the first symptom is a
dev or CI environment where nobody can submit anything.

**Fixed** by lifting the collapse out of the hook into `csrf::collapse`, which
is a plain function and therefore testable despite T-BL1. It is generic over
the error, so **the return type cannot carry the distinction** — the decision
now lives in the signature, not only in a doc comment. Three tests pin it,
including an equality assertion that a fetch failure is indistinguishable from
a pending fetch, and one that crosses to `api::csrf_header_value` to show a
collapsed `None` still submits. Mutation-checked: making `collapse` treat the
error case differently fails
`a_fetch_error_is_indistinguishable_from_still_loading`.

**This does NOT unblock W-BL4 by itself.** W-BL4's note says a real fix needs
the three states *separated*, so that disabling on "still loading" alone
becomes possible. This entry deliberately does the opposite — it makes the
collapse harder to undo by accident. Separating them means a **second**
accessor exposing the three states, leaving `use_csrf_token` collapsing as the
default so nobody can accidentally gate on an error. That accessor was not
added here: it would have no caller until W-BL4 is actually done, and adding
API ahead of its consumer is the speculative generality this codebase avoids.

---

## Pre-existing, unrelated to Branch 4

### P-BL1 — FIXED — `api::bars` had no auth check

A `#[server]` endpoint querying the marketdata DB, publicly reachable
regardless of the auth guard.

### P-BL2 — FIXED — five `#[server]` GET proxies duplicated the same forward/log/status/json block

A `forward_get_json::<T>` helper would make the error-hygiene invariant
enforceable in one place instead of five.

---

## Strategy registry

### P-BL3 — FIXED — `GET /auth/csrf` was fetched twice on every screen that mutates

**The sibling of B5-BL3**, filed 2026-08-02 because it was named in that
entry's fix note and then never given an entry of its own — so it was invisible
to a status audit.

`crate::csrf::use_csrf_token` / `use_csrf_state` is its own
`use_resource(csrf_token)` per component instance. `NavHeader` calls one (for
Sign out) and so does every screen that mutates — `screens::trading` for
place/close/cancel, `screens::admin_panic` for the sweep — so mounting either
fires two independent `GET /auth/csrf`.

**Harmless today**, exactly as B5-BL3 was: a cheap authenticated read, and both
copies see the same token. Filed for the same reason B5-BL3 was — it is the
shape that becomes a request storm the moment either copy gains a restart
trigger, and two independent resources can disagree transiently.

**FIXED 2026-08-02**, exactly as predicted: `csrf::provide_csrf` /
`use_csrf_resource` mirror `components::capabilities`'s pair, `RequireAuth`
provides both, and `use_csrf_token` / `use_csrf_state` read the shared
resource. Counted at the wire on a single `/trading` load — which mounts
`NavHeader` **and** the trading screen, the two that used to fetch
independently: **one** `/api/csrf_token`, down from two.

Live paper run on the same build: place `0.0005 BTC-USD.X` → filled, arm and
confirm Close → filled, then Sign out → navigated to `/login` with no "still
signed in" warning. All three mutating paths carry the shared token. Account
left flat.

### R-BL4 — FIXED — the promotion verdict was self-asserted by any service-token holder

**What R-BL1's fix does not reach.** `POST /strategies/{id}/versions/{version}/promotion`
is now gated to `service` and `admin`
(`services/core-api/src/strategy_registry/guard.rs`), which closes the
*human* forge path. It does not make the gauntlet unbypassable, because:

- `service` is **one shared principal**. `agent-runner` — the LLM service —
  presents the same `BOT_SERVICE_TOKEN` as `tools/promote`. Nothing
  distinguishes "a report `crates/promotion` actually produced" from "a report
  something with the token typed".
- core-api parses **only the `verdict` string** out of the body
  (`Verdict::from_report_json`) and stores the rest as opaque jsonb. Nothing
  checks that a backtest ran, that the `recomputed` block is self-consistent,
  or that `stated == recomputed`. The geometry recompute that
  `crates/promotion::check` exists to enforce runs entirely **offline, in the
  submitter**.

So the trust boundary is "whoever holds the token computed honestly". This is
the project's recurring shape once more: a real gate with nothing forcing its
input to be what the gate assumes.

~~**Why deferred:**~~ **BUILT — corrected 2026-10-01.** core-api does
recompute the gate server-side: `strategy_registry::gate::authoritative_verdict`
reads the geometry from the **stored** spec, and `gate.rs` emits
`recomputed_mismatch` / `pass_contradicted`. `strategy_registry/mod.rs`
declares `pub mod backtest_gate`. Record:
`docs/verification/2026-08-02-rbl4-promotion-gate.md`, and the closure note
appears ~840 lines further down this same file. The "why deferred" paragraph
survived its own closure. Still genuinely open from it: **per-service tokens**,
so `agent-runner` and `tools/promote` are distinguishable.

**Blast radius is unchanged from R-BL1's** — a forged strategy is a misleading
UI and a leaderboard entry, not a live order, because `approved` does not cause
trading (see R-BL2).

### R-BL1 — FIXED — a non-admin human session could forge a strategy approval

Fixed on branch `registry-hardening`. `require_auth` admits either a service
token or any human session, so both POST routes accepted an ordinary `trader`.
They are now additionally layered with `guard::require_registry_writer`
(`service` or `admin` only); the three GET routes are deliberately **not**
gated, because web-ui's `/factory` screens read them from a plain human
session. Pinned by five unit tests on the guard and three Postgres-gated
integration tests driving the real merged router
(`tests/strategy_registry_http_it.rs`).

The remainder is **R-BL4** above — read it before assuming the gauntlet cannot
be bypassed. The original entry follows for context; delete it once R-BL4 is
closed.

<details><summary>Original R-BL1 (fixed)</summary>

**The most serious open item in this file.** `POST /strategies` and
`POST /strategies/{id}/versions/{version}/promotion`
(`services/core-api/src/strategy_registry/http.rs`) sit behind `require_auth`
with **no admin gate and no role check anywhere in `strategy_registry/`** —
`AuthedUser` is never read there. `require_auth` admits *either* a service
token *or* a human session + CSRF.

So a logged-in human can POST a hand-written `{"verdict": "Pass"}` at a
strategy version and flip it to **approved**, bypassing the geometry gate, the
backtest, and `crates/promotion` entirely. `Verdict::from_report_json` parses
only the `verdict` string; the rest of the report is stored as opaque jsonb and
never validated — nothing checks that a backtest ran or that the `recomputed`
block is self-consistent.

**Blast radius today** is a misleading UI rather than a live order, because
approved status does not cause trading (see R-BL2). But a forged strategy is
indistinguishable from a legitimately gated one, and it **is ranked on the
leaderboard** — `parse_backtest` reads `report->'backtest'` from whatever jsonb
was stored, so a fabricated backtest block scores.

**It is latent only because nothing calls those routes but `agent-runner`.**
It becomes reachable the moment a UI gains a `#[server]` proxy under
`/strategies`, since such a proxy is trivially copy-pasteable to the POST
paths. SP4's spec forbids adding one; that is a convention, not a guarantee.

**Why it is not a one-liner:** `require_admin` as written would also reject
`agent-runner`'s service token, which is the legitimate caller. The fix must
admit the service principal while denying a non-admin human — a small design
question, not a mechanical change.

</details>

### R-BL2 — FIXED — the *copy* half: `approved` did not mean the strategy trades, and nothing said so

The one-line copy fix this entry called "the cheapest open item in this file"
is done: `/factory/:id` now renders a note, **on `Approved` only**, saying that
approval means the version cleared the promotion gates rather than that it is
running, and that deploying a spec is a separate manual values-file step.

**The substance is a separate, still-open entry — see `R-BL5`.** This entry
covers only the copy. Splitting it out on 2026-08-02 because leaving a live
gap inside an entry headed FIXED is how it went uncounted: a status audit
listed four open items and missed this one. Original entry:

<details><summary>Original R-BL2</summary>

`bot-runtime` loads its spec from `STRATEGY_SPEC_PATH`
(`services/bot-runtime/src/main.rs`), never reads the registry, and that
variable has **zero occurrences in any `deploy/k8s/overlays/`**. bot-runtime is
deployed in every environment and permanently idle. The registry→execution
bridge was deferred deliberately and is recorded as out of scope in both the
registry-promotion design and CLAUDE.md's phase-3 notes.

An operator reading `status: approved` will reasonably assume the strategy is
trading. Nothing on any screen corrects that.

**Why it is still open (rewritten in SP5 — the original justification is
void).** It was originally filed because SP4's scope was strict parity with the
React screen, which also said nothing. `web/` is deleted (SP5, commit
`efcb3e0`), so that argument no longer exists and is not being replaced with
another one: **the copy fix should now simply be made.** It is one line on
`/factory/:id` — "approved ≠ deployed; deployment is a manual values-file step"
— with no design question, no new fetch, and no dependency on the bridge.

It was not fixed in SP5 only because SP5 is a cutover branch: its diff is
logout, the signed-in identity, the WS heartbeat, the `ETH-USD.X` quote row,
the bootstrap runbook, and the deletion itself. Adding product copy to a screen
the branch does not otherwise touch would have been unreviewed scope creep in
the branch whose whole job was removing things. **This is now the cheapest open
item in this file, and it has no remaining defense — it should be the next one
picked up.** The real fix is still the registry→execution bridge, which is its
own feature.

</details>

### R-BL5 — FIXED — nothing bridged the registry to execution, so every deployed bot-runtime was idle

**Fixed 2026-08-04**, in four slices, each its own branch and merge:

1. **Versioned attribution** — `order_submissions.strategy_version` (nullable),
   `OrderRequest.strategy_version`, and a `StrategyKey { id, version }` in the
   FIFO engine. No behaviour change; a proptest pins that per-id totals cannot
   move because versioning was introduced.
2. **The active-version pointer** — `strategy_active_versions` plus an
   append-only `strategy_activation_events` audit, with activation gated on
   `require_admin`, **never** `may_write`.
3. **The bridge** — bot-runtime resolves its spec from the registry at the
   activated version, polls the pointer, and exits 0 when it moves. The base
   manifest sets `STRATEGY_ID`, so it is reachable in a deployment rather than
   only in code.
4. **Handover accounting** — `strategy_handovers` replayed as synthetic transfer
   pairs at the mark, with the restart-≠-handover comparison server-side and
   transactional.

Live-verified against the Alpaca paper account:
`docs/verification/2026-08-04-r-bl5-bridge.md` and
`docs/verification/2026-08-04-r-bl5-handover.md`. Both record what was NOT
proven as well as what was.

**Three things are split out rather than left inside a FIXED entry** — this
file's own rule, learned the hard way when a live gap sat inside a heading that
read FIXED and went uncounted in a status audit: **`R-BL6`** (deployment
existence vs. a controller), **`R-BL7`** (no activation UI), **`R-BL8`** (no
bot-emitted order or handover proven end to end, for want of a bar source).

Original entry follows.

<details><summary>Original R-BL5</summary>

**Split out of R-BL2 on 2026-08-02.** R-BL2 bundled a one-line copy fix (done)
with this, and its heading then read `FIXED`, so a status audit counted four
open items and missed the largest functional gap in the platform.

**Verified still true 2026-08-02:** `bot-runtime` takes its spec from
`STRATEGY_SPEC_PATH` (`services/bot-runtime/src/config.rs`), never reads the
strategy registry, and that variable is set in **zero** `deploy/k8s/overlays/`
files. Unset means health-only boot. So bot-runtime is deployed in every
environment and **trades nothing, anywhere** — and `agent-runner` can author a
spec, `tools/promote` can gate it, core-api can mark it `approved`, and the
leaderboard can rank it, with no path by which any of that reaches execution.

The service's own module doc claimed it "executes registry-approved strategy
specs"; that line is corrected in the same commit as this entry, because a doc
asserting the bridge exists is how the gap stays invisible.

**The four design questions are now ANSWERED** (operator, 2026-08-02). What
remains is implementation, not deliberation.

**1. Selection lives in the database, set administratively.** Not a values
file. CLAUDE.md #7 ("live is a values-file promotion, never a code branch")
governs *paper→live environment* promotion and does not reach strategy
selection — an earlier draft of this entry misapplied it. The registry is
already a database keyed `(id, version)`, so the active pointer belongs beside
what it points at, and it buys a real **deactivate**, which today does not
exist for bots at all (the only stop is scaling a deployment to zero).

> **The one hard constraint this creates.** `strategy_registry::guard::may_write`
> admits `ROLE_SERVICE`, and `agent-runner` holds that token. If activation
> sits behind the same guard, the LLM pipeline can author → promote →
> **activate into live execution** with no human in the loop, which is
> principle #1 exactly. Activation must be gated on `require_admin` — a human
> admin, never the service token — deliberately a *different* guard from the
> rest of the registry, with a test asserting the service token is refused
> (same shape as R-BL1's). A values file could not be written by agent-runner;
> a registry row can.
>
> Also: **refuse to activate a version that is not `approved`**, or activation
> becomes a way around the promotion gauntlet R-BL4 exists to enforce.

**2. Restart, not hot-reload.** Safer, and cheaper than it looks: bot-runtime
already aborts startup on a bad spec, so the "keep running the old spec if the
new one fails to load" logic never has to exist. It also avoids the cold-start
dead zone a mid-stream swap would create — `spec_engine::indicators` holds a
rolling window and returns `None` until it fills, so a hot-swapped spec is
blind for `period` bars.

> **Mechanism:** reading the pointer only at boot would mean flipping it
> administratively does nothing until someone restarts the pod. Instead
> bot-runtime **polls the pointer and exits cleanly when it differs from the
> version it booted with**; k8s restarts it onto the new spec. Administrative
> control with restart semantics and no hot-reload machinery.

**3. The new strategy inherits open positions and manages them from there.**
This is already the behaviour — `driver.rs` reads `get_positions()` every bar
and hands it to the interpreter as `EvalCtx.positions` — so the mechanism is
free. The **accounting** is not.

> Transfer at fair value: the handover marks the position to market, the old
> strategy books its P&L up to that mark, and the new strategy measures its own
> delta from there. Clean under partial exits, because the whole position
> re-bases at once. The mark should be **the first bar close the new spec
> sees** — the same input the spec itself acts on, so no gap is attributed to
> whichever strategy happened to be booting.
>
> **The trap: restart ≠ handover.** A pod eviction, a crash or an ordinary
> deploy all restart the process. Re-basing on "process started" would silently
> re-base on every one of them and inflate the old strategy's attributed P&L.
> It must key on *the active version actually changed*, compared against what
> the previous process booted with.
>
> **What is missing today — corrected 2026-08-02.** An earlier version of this
> paragraph claimed there was "zero per-order strategy attribution" and that
> the leaderboard's live P&L was "display-only". **Both were false**, and both
> were written without checking. In fact:
> `order_submissions.strategy_id` exists and is populated (bot-runtime's
> `sink.rs` tags the body, `submit::db::write_ahead` persists it),
> `leaderboard.rs` joins it onto `oms_orders` and replays every filled order
> through `fifo::realized_pnl_by_strategy`, and that number carries
> `W_PNL = 0.2` of the composite score. The FIFO attribution design was
> specified *and shipped* (`docs/superpowers/specs/2026-07-27-live-pnl-fifo-attribution-design.md`).
>
> What is **actually** missing is narrower and is specified in
> `docs/superpowers/specs/2026-08-02-versioned-attribution-and-handover-design.md`:
> attribution is keyed on `strategy_id` **alone**, with no version — so two
> versions of the same strategy are one bucket, which is precisely the split a
> handover has to make. And the transfer-at-mark rule above *conflicts* with
> FIFO's core principle that P&L accrues to whoever opened the lot; the spec
> resolves that by modelling the handover as a synthetic transfer rather than
> as an exception in the money math.
>
> **The old strategy's figure is an *attribution*, not cash.** No money moves
> at the mark, and it will not tie to the broker's realized P&L. Given how hard
> this codebase works to keep derived numbers from reading as broker truth (the
> three-number positions panel; B4-BL6's "unknown" vs "0"), it must be labelled
> attributed or it becomes the next B4-BL6.

**4. Deployment-per-strategy stays.** A restart then blasts one strategy rather
than every strategy sharing a process, and the exit-on-pointer-change trick
works per-pod with no coordination.

> **Residue worth knowing before starting:** the pointer controls *which
> version* a strategy runs, not *whether the strategy runs at all*. A pod that
> does not exist cannot poll a pointer, so approving a brand-new strategy still
> requires someone to create its deployment. Full administrative control would
> need either a deployment per registered strategy scaled 0/1, or a controller
> that reconciles deployments against the registry. Neither is decided, and
> neither blocks the version-selection work above.

**Blast radius today is zero orders, not wrong orders** — the platform is inert
rather than incorrect, which is the right failure direction and the reason this
has not been urgent. R-BL2's copy fix is what stops an operator inferring
otherwise from a green `approved` badge.

</details>

### R-BL6 — SUPERSEDED, see the R-BL6 entry above (duplicate id)

**This is a second, older `R-BL6` entry, and until 2026-10-01 it read as
live** — top-level prose, no `FIXED` marker, asserting that "Full
administrative control needs a decision that **has not been made**". The
decision was made on 2026-08-05, the controller was built 2026-08-06
(`services/strategy-controller/`, whose `lib.rs` opens "The strategy
controller (`R-BL6`)"), and it was cluster-verified 2026-08-09. The
authoritative entry is the one headed **"R-BL6 — FIXED"** earlier in this file.

This is the duplicate-id hazard this file already recorded once, for `R-BL9`:
"Was never open — a duplicate entry read as open while the same id was marked
FIXED elsewhere." Kept rather than deleted, per the header's rule, but archived
so it cannot be read as current.

<details><summary>Original second R-BL6 entry (superseded)</summary>

Split out of `R-BL5` on 2026-08-04, where it was recorded as known residue
rather than discovered afterwards.

A pod that does not exist cannot poll a pointer. Approving and activating a
brand-new strategy therefore still requires someone to create its Deployment by
hand — the base manifest carries exactly one `bot-runtime` with a hardcoded
`STRATEGY_ID`.

Full administrative control needs a decision that has not been made: **a
Deployment per registered strategy scaled 0/1, or a controller reconciling
Deployments against the registry.** Neither is obviously right — the first is
plain YAML that grows without bound, the second is a real operator to write and
own — and choosing wrongly is worse than the current honest limitation.

Not urgent: with one strategy deployed, activation works today.

</details>

### R-BL7 — FIXED 2026-08-06 (code) — activation has an operator UI

`screens::strategy_detail::ActivationPanel`: the current pointer state,
Activate on Approved versions, Deactivate when something is active, and a
two-step confirmation.

**The confirmation copy is the substance, not decoration.** Activate names the
consequence in the first clause — "This starts live trading: bot-runtime will
run this version and place real orders" — because a generic "Are you sure?" gets
answered reflexively. Deactivate states what it does **not** do: the position is
LEFT OPEN, still protected by its broker-held stop. That is the part that
surprises, and an operator expecting a flatten who does not get one is left
holding risk they believe they closed.

**Hiding a control is convenience, never the boundary.** core-api gates on
`require_admin` and 409s a non-Approved version; the panel agrees with those
rules so it does not offer actions guaranteed to fail, but the authority stays
server-side (principle #1). A non-admin reaching the endpoint still gets 403.

`None` from the pointer read means BOTH "nothing active" and "we do not know",
so the panel renders "Checking what is active…" until the read settles rather
than the reassuring "Nothing is running". An unreachable POST re-reads the
pointer and says the change MAY have taken effect — it is not reported as a
failure, because it may have succeeded.

~~**Not yet verified against a running core-api.**~~ **VERIFIED live
2026-08-09 through the browser** —
`docs/verification/2026-08-09-r-bl7-activation-ui.md`: real admin session with
TOTP against `cargo run -p core-api` + `dx serve`, activate and deactivate
both exercised, both confirmations seen, and the run found and fixed a real
defect (the panel was gated on `admin_available`, hiding a working control
from a signed-in admin). The index table in this file has said so since that
day. This paragraph claimed otherwise until 2026-10-01.

<details><summary>Original R-BL7</summary>



Split out of `R-BL5` on 2026-08-04.

`POST /strategies/{id}/versions/{version}/activate` and `.../deactivate` are
admin-only and reachable only by curl with a session cookie and a CSRF token.
`/factory/:id` now correctly says a version trades only once an admin activates
it — and then offers no way to do that.

Shape of a fix: an Activate/Deactivate control on `/factory/:id`, shown on
`Approved` only (the guard already refuses anything else with 409), plus the
current pointer state so an operator can see what is running. It is a genuine
screen change with a confirmation-affordance question attached — this activates
live trading — which is why it is filed rather than bolted on at the end of the
bridge work.

</details>

### R-BL8 — FIXED — no bot-EMITTED order had been proven end to end, and it turned out never to have worked

**Fixed 2026-08-04** — `docs/verification/2026-08-04-r-bl8-bot-emitted-order.md`.

Closing this found that **the bot order path had never worked at all**. Three
real broker rejections, each uncovering the next: a notional with more than 2
decimals; `crypto orders not allowed for advanced order_class: otoco`; and
`fractional orders must be simple orders`. None was reachable by any test,
because no bot order had ever left the process — which is precisely the gap this
entry existed to close, and exactly why it was worth closing.

A notional order is fractional by definition, so the shape bot-runtime sent
(notional + attached bracket) was refused for **every** asset class. Entries now
size in **whole shares**, which is the one shape that carries both protective
legs atomically with the entry. Proven live: an AAPL bracket accepted at Alpaca
with `stop 296.4` and `limit 343.2` both `held`, from a genuinely bot-emitted
order carrying `strategy_version`.

**Crypto is split out as `R-BL9`** rather than left inside a FIXED entry.

<details><summary>Original R-BL8</summary>

Split out of `R-BL5` on 2026-08-04. Recorded in both verification records under
"NOT proven".

`bot-runtime` consumes `md.bars.1m.v1`, and the local verification rig
(`docker run` Postgres + `cargo run -p core-api`) has no Redpanda, so no bar
ever reached `driver::on_closed_bar`. What that leaves unproven:

- The driver emitting an order carrying `strategy_version` on a real bar. The
  ORDER PATH was proven by submitting the exact body `sink.rs` builds, with the
  same service token, and it filled at the broker — but the driver was not the
  thing that sent it.
- `FirstBarReport` firing against a live core-api. Its behaviour is unit-tested
  (fires once, at that bar's close, retries on failure) and the endpoint it
  calls is live-verified, but the two have never met.

Closing this needs the Redpanda rig (`docs/` local E2E recipe) plus a bar
source, not new code. Until then, the handover machinery is proven at every
seam except the one that starts it.

</details>

### R-BL9 — FIXED 2026-08-04 — crypto bot trading was refused at boot, because Alpaca will not hold a crypto bracket

> **This entry is the ORIGINAL statement of the problem, kept for its
> reasoning. It is FIXED.** The resolution is the table under
> "Crypto protective stops (R-BL9, R-BL10, R-BL11) — FIXED" near the top of
> this file; record: `docs/verification/2026-08-04-r-bl9-protective-stop.md`.
> The "Shape of a fix" below is what was actually built, and **crypto bots now
> boot**.
>
> This header used to read as open, undone work while the same id was marked
> FIXED elsewhere in the file. That contradiction cost a session's opening
> confusion on 2026-08-06 — exactly the failure this file's header warns about.
> Corrected then.

Split out of `R-BL8` on 2026-08-04. `bot-runtime` rejected a crypto
`signal_based` spec at boot with a reason, rather than emitting orders the
broker refuses.

**The constraint, measured against paper — not read from documentation:**

| asset class | attached bracket | standalone `stop` | standalone `stop_limit` |
|---|---|---|---|
| crypto | refused (`not allowed for advanced order_class`) | refused (`invalid order type for crypto order`) | **accepted** |
| equity, whole share | **accepted** | accepted | accepted |

So a crypto position CAN be given a broker-held stop — but only as a separate
`stop_limit` placed **after** the entry fills, never attached to it. Two things
follow, and both are why this is filed rather than patched:

1. **Nothing triggers on a fill today.** `bot-runtime` acts on bar closes, so
   placing the stop there would leave the position unprotected for up to a full
   bar — an hour on `btc-reversion-v1`'s 1h timeframe. That is the in-memory
   mental stop principle #6 bans, wearing a different hat. The fill event
   already arrives at core-api (`oms/consume.rs`), and `order_submissions`
   carries `strategy_id`/`strategy_version`, so a bot-originated fill is
   identifiable there — which is where the stop belongs, on the one order path.
2. **A crypto stop and take-profit cannot coexist.** There is no OCO for crypto,
   and the `stop_limit` reserves the whole position — the
   `insufficient balance ... available: 0` response on a subsequent limit order
   is that reservation, not a capability limit. The stop is the safety-critical
   leg, so it wins, and `exit.take_profit_pct` becomes unenforceable AT THE
   BROKER for crypto.

   Note this is narrower than it sounds: `spec_engine::exit` evaluates
   `take_profit` on every bar close and emits its own `Exit` intent, so the
   strategy still takes profit — it loses *intrabar* precision, not the
   behaviour. The same is not true of the stop, which is why the two are
   treated differently: a missed take-profit costs upside, a missed stop costs
   capital.

**Shape of a fix:** persist the computed stop level with the entry; place the
`stop_limit` from core-api when the bot-originated fill arrives; and extend the
existing unprotected-position detection (`admin/panic_report.rs`,
`admin/cancel_scope.rs`) into a reconcile sweep so a lost fill event surfaces as
"bot position with no protective order" rather than silence. Then lift the boot
refusal.

**Not urgent:** equities trade today, proven live, so the bridge is not blocked
on this.

### R-BL3 — FIXED (decided) — the `Retired` status was unreachable

`StrategyStatus::Retired` parses in the `?status=` filter and renders as a tab,
but **no code path sets it** — `Verdict::to_status` maps only Pass→Approved and
Fail→Rejected. The tab is empty by construction: it advertises a lifecycle
state the system cannot produce, and an operator clicking it learns nothing
except that nothing is retired, which is true by construction rather than by
observation.

**RESOLVED — the decision was made and shipped. Corrected 2026-10-01.** This
block said "a product decision nobody has made: does retirement exist as a
concept on this platform?" and "this is still filed rather than patched". Both
were false by the time anyone re-read them.

The operator answered it, recorded verbatim further down this same file: *"no
not at the moment, we can do retirement later"*. The chosen exit — drop the tab
— is in the code: `services/web-ui/src/screens/factory.rs:211` comments "Three
tabs, not four: `Retired` is deliberately absent", and line 390 asserts
`!TAB_STATUSES.contains(&StrategyStatus::Retired)`.

A retire *transition* (a registry endpoint, an audit trail, a decision about
promotions of a retired version) remains deliberately unbuilt — that is the
"later" the operator named, not an open defect.

<details><summary>Original R-BL3 deferral reasoning (superseded by the decision)</summary>

It was filed as "ported anyway under SP4's strict-parity scope". `web/`
is deleted (SP5, commit `efcb3e0`), so there is nothing left to be faithful to
and no parity cost to either fix.

The two exits are not equivalent and cannot both be right —

- *Drop the tab* (and the `Retired` filter value) if strategies are only ever
  approved or rejected. Smallest diff, and honest about today's behaviour.
- *Add a retire transition* if an approved strategy must be able to stop being
  eligible without being retroactively marked Rejected. That is a registry
  change (a transition endpoint, an audit trail, a decision about what happens
  to promotions of a retired version), not a UI change.

</details>

## Strategy factory UI (SP4)

### F-BL1 — FIXED — the factory status tabs had no ARIA tab semantics

`/factory`'s status filter (`services/web-ui/src/screens/factory.rs`) is four
plain `button` elements with visual active/inactive styling only — no
`role="tablist"` on the container, no `role="tab"`/`aria-selected` on each
button, and no roving-tabindex/arrow-key navigation between them. The React
reference's MUI `Tabs`/`Tab` components provide all of this for free; the
Dioxus port does not.

**Reachable today, not hypothetical:** every operator using a screen reader
hits this the moment they land on `/factory` — the four buttons announce as
plain buttons in document order, with no indication they form a single
tab group or which one is currently selected.

**Operable, not broken:** each tab is a real, focusable `button` in the
normal Tab order, individually activatable with Enter/Space. What's missing
is the *semantic grouping and state*, not basic keyboard operability.

**Why deferred:** flagged during SP4 Task 3 review rather than fixed inline.
The crate already has an established `role` vocabulary (`role="status"` /
`role="alert"` appear throughout `screens/trading.rs`, `components/mod.rs`,
and this same file's own failure banner), so the fix is applying an existing
pattern, not inventing a new accessibility category from scratch — filed
specifically so "no prior pattern in this crate" isn't reused as a reason to
skip it again on `/factory/:id` (Task 4) or any later screen.

**Shape of a fix:** wrap the tab buttons in a `div { role: "tablist",
aria-label: "strategy status filter" }`; give each `button` `role: "tab"` and
`aria-selected: "{status() == s}"`; add roving `tabindex` (0 on the selected
tab, -1 on the rest) plus a keydown handler for Left/Right/Home/End, matching
the standard ARIA Authoring Practices tabs pattern MUI's `Tabs` already
implements.

### F-BL2 — FIXED 2026-08-06 — the spec panel has a version selector

`SpecPanel` now renders `selected_version(&versions, chosen())` instead of
`versions.first()`. Every version was **already fetched and held in memory**, so
this was a display gap, not a data one — the fix is a `<select>` plus a
"showing v2 (Approved)" label so the spec on screen can never be misread as the
strategy's current state.

Three behaviours are pinned by tests because each has a failure it prevents: no
selection shows the newest (unchanged prior behaviour); an unknown selection
falls back to the newest rather than an empty panel, since the value arrives
from a form control; and the selector is hidden entirely for a single-version
strategy, because a select with one option implies a choice that does not exist.

**Half of this entry was already done.** It claimed `PromotionEntry` "drops
`promotion.version` on the floor" — `F-BL5` fixed that, and each promotion has
rendered a `v{version}` chip since. The entry was never updated. Corrected here
rather than left to mislead the next reader, the same way the duplicate `R-BL9`
was.

<details><summary>Original F-BL2</summary>



`/factory/:id` fetches every version of an id and renders exactly one of them.
`screens/strategy_detail.rs`'s `SpecPanel` reads `versions.first()`; older
versions are fetched, held in memory, and never shown. The promotion history
below it lists attempts across *all* versions but **no entry says which version
it belongs to** — `PromotionEntry` renders verdict, timestamp, backtest line and
violations, and drops `promotion.version` on the floor.


**Reachable today, and it was staged during live verification**
(`docs/verification/2026-07-31-sp4-factory.md`): a strategy with three approved
versions lists three rows on `/factory`, all three linking to the same detail
page, which then shows one spec and two promotions with nothing tying either
promotion to a version. An operator asking "what did v2 look like, and which of
these two Passes was v2's?" cannot answer it from this UI.

**This is inherited, not introduced** — historical context only, and no longer
a reason for anything. The React screen had the identical defect:
`git show be6220a:web/src/screens/StrategyDetail.tsx` line 81 reads
`const latest = versions[0];`, and its `PromotionEntry` dropped the version the
same way. `be6220a` is the last commit in which `web/` existed; SP5 deleted the
directory in `efcb3e0`, so that path resolves only through git and the command
above is the citation.

**Why it is still open (rewritten in SP5 — the original justification is
void).** It was filed as "fixing it would have been a deliberate parity break".
There is no parity scope any more, and the entry is deliberately **split** by
what survives that:

- The **version selector** on the spec panel is a genuine deferral that stands
  on its own. It is a new control with real design questions — what the
  selector looks like, whether the promotion list filters with it or stays
  whole, what a deep link to a specific version means, and what happens when a
  version is selected that has no promotions. That is a feature, not a patch,
  and no reference implementation ever answered those questions either.
- **Stamping the version onto each promotion entry has no defense left at
  all.** The field is already deserialized and then discarded; showing it is
  additive, needs no fetch, and answers the exact question an operator is
  stuck on. That half is tracked as **F-BL5**, which SP5 unblocks — see there.

**Why it is not cosmetic:** the registry is versioned precisely because a
re-register does not overwrite (`migrations/0005_strategy_registry.sql`,
`PRIMARY KEY (id, version)`), and promotion rows are keyed to a specific
`(id, version)`. The one screen that exists to explain a strategy's history
discards the axis that history is recorded along.

**Shape of a fix:** show `version` on each promotion entry (the field is already
on `PromotionRow` and already deserialized), and add a version selector to the
spec panel defaulting to the newest — `versions` is already in hand, so neither
needs a new fetch.

</details>

### F-BL3 — FIXED — an unknown id claimed "No promotion attempts yet."

`/factory/does-not-exist` renders the Spec panel's amber "No such strategy, or
it could not be loaded." and, directly beneath it, the Promotion history panel's
plain "No promotion attempts yet." The second line is a confident, specific
claim about the history of something the line above just said does not exist,
and its "yet" implies it does.

**Not the B4-BL6 shape, and not a lie** — this is *not* "we couldn't ask"
rendering as "there is nothing". core-api was asked and truthfully answered
`[]`: `GET /strategies/{id}/promotions` returns an empty list for an unknown id
by design (`strategy_registry/http.rs::list_promotions`, whose doc says so), and
`api::strategy_promotions` deliberately does not treat that as an error. The
defect is only in the **copy**, which reads as though the strategy exists.

**Why the port and the reference differ here:** React collapses both fetches
into one `Promise.all().catch()`, so an unknown id there shows a single error
and neither panel. The Dioxus screen's independent fetches are the better
design — they are what let a *promotions* failure stay distinct from a
*strategy* failure, which was observed working during live verification — and
this is the one place that independence surfaces an awkward pairing.

**Shape of a fix:** when the strategy resource resolved to `Err`, render the
promotion panel's empty state as something that does not presuppose existence
(or suppress the panel body entirely) rather than reusing the
never-promoted-yet copy.

### F-BL4 — FIXED — `/factory/:id` rendered two contradictory "Dashboard" links

Found by the whole-branch review; **neither per-task review could see it**,
because Task 3 reviewed the list, Task 4 the detail, and `NavHeader` predates
both.

`services/web-ui/src/screens/factory.rs` drops React's in-page nav entirely and
relies on `NavHeader`. `services/web-ui/src/screens/strategy_detail.rs` keeps
React's in-page links **on top of** `NavHeader`. So the detail screen renders
`NavHeader`'s "Dashboard" → `Route::Dashboard` (`/dashboard`) and, a few pixels
below, its own "Dashboard" → `Route::Leaderboard` (`/`). Two identical labels,
two different destinations, one viewport.

**Shape of a fix:** align the detail screen's in-page nav with the list's
`NavHeader`-only port. Cosmetic, but it is the kind of thing that makes an
operator distrust the rest of the screen.

### F-BL5 — FIXED — label each promotion entry with its version, and reconcile the badge/chip status contradiction

**The version label shipped** on branch `registry-hardening`: each promotion
entry on `/factory/:id` now renders a `v{version}` chip beside its verdict, so
two `Pass` entries are no longer indistinguishable. `PromotionRow.version` was
already deserialized and discarded; showing it needed no fetch and no decision.

~~**Two things in this entry remain open**~~ **Both have since shipped —
corrected 2026-10-01.** This list survived its own fixes; the closure note at
the end of this file already records the first one.

1. ~~The badge/chip contradiction is untouched~~ — **fixed.** The chip names
   the version it describes: `strategy_detail.rs:240`
   `pub(crate) fn status_chip(...)` renders `v{n} {status}`, pinned by the test
   `the_status_chip_names_the_version_it_describes`. And the divergence is
   explained rather than left bare — `mixed_status_note` (`:252`) appears only
   when the versions disagree, with its own test set.
2. ~~The spec panel still shows only the newest version, still correctly
   deferred~~ — **shipped 2026-08-06** as `F-BL2`, whose heading in this file
   reads "FIXED — the spec panel has a version selector".
   `strategy_detail.rs:705` `fn selected_version(...)` feeds a `<select>` at
   `:899`, with five tests. Calling it "correctly deferred" was wrong on the
   same day the sibling entry declared it done.

Original entry:

<details><summary>Original F-BL5</summary>

**Sharpens F-BL2, and the first half should have shipped.** F-BL2 bundles a
genuine feature (a version selector for the spec panel — correctly deferred)
with a change that is purely **additive**: `PromotionRow.version` is already
deserialized (`services/web-ui/src/factory/types.rs`) and then dropped on the
floor when the entry renders (`screens/strategy_detail.rs`).

**SP5 unblocks this entry rather than exposing it.** This was always an
argument *against* F-BL2's parity shield — the change adds a field React
omitted rather than altering anything React showed, so it was never a parity
break in any meaningful sense. Deleting `web/` (commit `efcb3e0`) removes even
that objection: there is no reference implementation to diverge from, so the
only remaining question is whether showing the version is right, and it plainly
is. Nothing about this entry now requires a decision from anyone.

An operator looking at two `Pass` entries with no way to tell which version
each belongs to is reading a screen that is quietly wrong about the one axis
the registry is versioned along.

**The sharper instance F-BL2 misses:** `list_by_status` is per-`(id, version)`
while the detail chip is `versions.first()`. So a strategy at v3 Rejected /
v2 Approved makes `/factory?status=approved` show a row badged **Approved**
that links to a page chipped **Rejected**, with no version displayed anywhere
to explain the contradiction. `spec_version=0.2` in the headline actively
invites misreading it as the strategy's version.

</details>

### F-BL6 — FIXED — three small consistency items in the SP4 surface

Grouped; each is small:
- **Status chips are capitalized** (`status_label(...)` → `Approved`) while the
  wire value core-api sends is `approved`. **Half-resolved by SP5:** the
  original complaint was partly that this diverged from React, and with `web/`
  deleted there is no longer anything to diverge from — the presentation is now
  simply this codebase's own choice, and a defensible one. What survives is the
  consistency argument, which is the part that mattered: SP4 disclosed and
  test-pinned the raw-JSON alphabetization, an equally cosmetic presentation
  decision, and left this transformation undocumented and unpinned in both code
  and tests. The standard this repo set for itself is **disclose or revert** —
  the remaining question is only whether the transformation is written down,
  not whether it matches anything.
- **Two error-hygiene conventions across three sibling proxies added in one
  commit** — `strategies` and `strategy` surface core-api's status code into a
  browser-visible message; `strategy_promotions` returns an opaque string. Both
  have precedent, but choosing both inside one task makes P-BL2's proposed
  `forward_get_json` helper harder to land, and the guard tests assert message
  text, so those strings are now load-bearing.
- **Contradictory id-charset assumptions.** `factory.rs` says strategy ids have
  "no charset guarantee at this boundary"; `api.rs` applies the
  instrument-registry predicate to them. The real guarantee —
  `^[a-z0-9][a-z0-9-]{2,63}$`, enforced at `POST /strategies` by
  `contracts::spec::parse_any` — is written down in neither, only in the
  verification record. `is_registry_shaped` is a strict superset today, so
  nothing misfires; if a future spec version relaxes the id charset (signal ids
  already permit `_`), the list would link to a detail screen answering "No
  such strategy" for a strategy that exists — the B4-BL6 shape, at the id seam.
  **FIXED:** the schema pattern is now cited in `is_registry_shaped`'s doc and
  subset-hood is pinned by
  `strategy_id_charset_is_a_subset_of_is_registry_shaped`, which generates
  every id the pattern can produce at its boundaries rather than sampling a
  few. The other two bullets of F-BL6 remain open.

---

## Web UI — post-cutover (SP5)

Filed from SP5's whole-branch review. `web/` is gone as of the SP5 merge; its
last state is `git show be6220a:web/…`.

### W-BL1 — FIXED — the WS read loop no longer terminated on stream exhaustion, and the comment said it did

`services/web-ui/src/ws/socket.rs` merges the read stream with a ping ticker via
`futures_util::stream::select`, which completes only when **both** inputs
complete — and `IntervalStream` never completes. So `read` ending is no longer
an exit, contradicting the comment beside it. The `Ping` arm is not a reliable
second exit either: `WebSocket.send()` on a CLOSED socket does not throw, so
gloo-net's `start_send` returns `Ok`.

The loop's **only** remaining exit is `Frame(Err) → break`, which holds today
solely because gloo-net 0.6.0's close callback pushes `CloseEvent` (→ `Err`)
*before* `ConnectionClose` (→ `None`). Before SP5, `while let Some(msg) =
read.next().await` terminated unconditionally.

**If that ordering ever changes, the socket pings a dead connection forever
with `Status::Open` and never reconnects.** Verified live across three idle
intervals and the ordering is real in the pinned version — but the invariant now
depends on a dependency's internal event order. Terminate explicitly instead.

Same pattern the ledger flagged one task earlier: a comment asserting a
guarantee the code does not provide.

### W-BL2 — FIXED — login collapsed 403 and 429 into "Invalid username, password, or code"

`services/web-ui/src/api.rs` justifies this as matching "core-api's own
anti-enumeration posture". **core-api does not hold that posture:** its `login`
handler deliberately answers `403 {"error":"mfa enrollment incomplete"}` and
`429 {"error":"rate limited"}` as distinct statuses, and the 403 is reachable
only *after* `password::verify` succeeds — so it leaks nothing to anyone not
already holding the password. React mapped both.

**SP5 raised the cost of this rather than lowering it.** `/setup` is gone, the
runbook is now the only enrollment path, and the runbook's own step 5 tells the
reader that a 403 is the signal to go back and finish enrollment — a signal the
UI destroys. Pre-existing code, surfaced by the cutover.

### W-BL3 — FIXED — `/login` had no pointer to the bootstrap runbook

React's login screen carried "First run? Set up an account". The runbook now
links forward to `/login`; nothing links back. One line of copy, and the only
discovery path for someone facing a fresh deployment.

### W-BL4 — FIXED — Sign out was clickable before the CSRF token resolved

`NavHeader` renders the control immediately. An early click sends an empty
`x-csrf-token`, core-api 403s, and the operator is told *"Sign out was not
confirmed by the server. You are still signed in."* Fail-safe and consistent
with the settled CSRF decision — but this is the one control where a spurious
"you are still signed in" is alarming rather than merely wrong.

### W-BL5 — FIXED — the bootstrap runbook named only one of two 404 causes

`docs/runbooks/operator-bootstrap.md` explains that `AUTH_ENABLED=false` leaves
`/auth/*` absent. It does not mention `main.rs`'s other empty-router arm: auth
**enabled** but no database also yields a 404 on `/auth/setup`. A reader hitting
404 is sent to check only one of the two causes.

### W-BL6 — FIXED — silence 2026-08-06, the product decision 2026-08-09

**Decided 2026-08-09: the quote table equals the registry.** Everything
orderable is quotable, so the curated subset is gone rather than annotated.

`dashboard::instruments()` derives from `order::ticket::instrument_choices()`
and `screens::trading` imports it, so one list feeds the quote table and both
WebSocket subscriptions — **there is no second list left to drift**, which is
stronger than the notice it replaces. `unquoted_orderable` / `unquoted_notice`
are deleted along with the const, because a notice that can no longer fire is
dead code.

Two things the change had to get right, both easy to get wrong:

- `CHARTED_INSTRUMENT` is an explicit const, **not** `instruments()[0]`. The
  derived list sorts by id, so `[0]` would have silently moved the chart from
  `BTC-USD.X` to `AAPL.US` — a product choice turned into an artifact of
  alphabetical order.
- The equality test asserts **both directions**. The test it replaces asserted
  only the subset direction, and that is precisely why `SOXL.US` stayed
  orderable-but-unquoted with a green suite. A second test pins that the list is
  *derived* rather than transcribed, because equality alone is satisfiable by a
  hand-maintained copy that happens to match today — which is the thing that
  drifted twice. Mutation-checked: a transcription in YAML order passes the
  equality test and fails the derivation test.

Verified live through the browser (five rows including `SOXL.US`, chart still on
`BTC-USD.X`) with a real paper order, account left flat:
`docs/verification/2026-08-09-r-bl6a-and-w-bl6.md`. Original entry follows.

<details><summary>Original W-BL6 (the 2026-08-06 half)</summary>

`SOXL.US` is orderable through the ticket with no visible quote row.
`instruments_is_a_subset_of_the_registry` pins the invariant that everything
shown is real, deliberately **not** that everything real is shown — widening it
is a product decision nobody has made. Recorded here rather than only in a code
comment, so the decision is visible.

**What was fixed.** There were three states, not two, and the third was the
defect: an instrument quietly orderable with no quote and **nothing anywhere
saying so**. `dashboard::unquoted_orderable` / `unquoted_notice` now name the
gap on screen ("Also orderable, with no quote shown here: SOXL.US").

This is correct under **either** answer to the product question, which is why
it did not need one: if the curated subset is deliberate, the notice explains
why `SOXL.US` has no row; if it is an oversight, the notice is what makes the
oversight visible. Only the silent third state is removed.

The set is **derived from the registry**, never hardcoded — a sixth instrument
surfaces on its own, rather than reproducing the accidental-omission bug
`instruments_is_a_subset_of_the_registry` exists to catch. A test pins that
derivation, and another pins that no notice renders when nothing is missing:
a permanent warning that is never true is noise, and noise teaches an operator
to stop reading notices.

**Still yours to decide:** should the quote table equal the registry? Nothing in
the code now depends on the answer.

</details>

---

## Notes added while fixing (2026-08-02)

### Note — W-BL4: what the fix deliberately did NOT do

The obvious fix — disable Sign out while `use_csrf_token()` is `None` — is
**forbidden**, and anyone picking this up should know that before starting.
`use_csrf_token` collapses "still loading", "fetch failed", and "no token
exists in this deployment" (`AUTH_ENABLED=false`, where `/auth/csrf` is not
mounted) into one `None`. Disabling on it would leave Sign out permanently
dead in every auth-disabled deployment — which is precisely what `csrf.rs`'s
settled decision 5 exists to prevent.

So only the message was improved: it now names the early-click cause and says
to retry, which is safe because logout is idempotent. **A real fix requires
separating those three states** — at which point disabling on "still loading"
alone becomes possible.

**Status after T-BL7, then W-BL4 (both 2026-08-02):** T-BL7 closed the
*testing* half — the collapse is pinned and deliberately hard to undo. W-BL4
then closed the rest exactly as predicted here: `csrf::use_csrf_state` is a
**second** accessor reporting `Loading`/`Ready`/`Absent`, with
`use_csrf_token` left collapsing as the default so no consumer distinguishes
by accident. Sign out disables on `is_pending()` only. The warning above still
stands for anyone tempted to teach `use_csrf_token` itself to distinguish —
that is what `csrf::collapse`'s tests exist to stop.

### Note — R-BL4 (continued): how it was closed

**Closed.** core-api no longer reads the verdict out of the submitted body. It
recomputes the geometry from the **stored** spec
(`strategy_registry::gate::authoritative_verdict`) and refuses:

- a report with no decodable `recomputed` block — a bare `{"verdict":"Pass"}`
  is not a gauntlet output (`recomputed_missing`);
- a `recomputed` block that disagrees with core-api's own recompute
  (`recomputed_mismatch`) — the fabrication check, and **config-free**, so it
  cannot false-positive when core-api and a submitter run different thresholds;
- a claimed `Pass` that core-api's own geometry gates contradict
  (`pass_contradicted`).

A submitted **`Fail` is trusted**, deliberately: it may rest on backtest
evidence core-api cannot reproduce, and a Fail approves nothing.

**Closed — the backtest half.** core-api no longer reads the submitted
`backtest` block for gating at all. `strategy_registry::backtest_gate` runs
core-api's **own** backtest over its **own** bars (`md_bars_1m` via
`marketdata-store`) through the same `backtester::run_backtest` → `spec_engine`
interpreter the submitter used, and gates on that. Verifying the submitted
numbers was rejected as an approach: the wire report carries no bar range, no
capital and no fee/slippage settings, and `tools/promote --bars` takes a local
file core-api may never have seen — there is no honest way to check them.

The stored report is rewritten: `backtest` becomes core-api's own summary and
the submitter's is preserved under `claimed_backtest`. Since
`leaderboard::parse_backtest` reads `report->'backtest'`, **the leaderboard now
ranks verified numbers with no change to the leaderboard itself.**

It fails closed. No bars, too few bars, an unreachable marketdata database, or
a verification that exceeds its time budget all refuse a `Pass` — "we could not
establish it" is never "it is true". The operational cost is real and
deliberate: a deployment with an empty `md_bars_1m` cannot promote anything
until it has data.

**Per-service tokens remain wanted** (not a verdict-integrity issue any more,
since neither `agent-runner` nor `tools/promote` can now assert a passing
verdict core-api has not reproduced — but distinguishing the two principals is
still worth having for audit).

### Note — W-BL1 / T-BL4: how they were closed (2026-08-02)

Both in one slice, because they are the same problem seen twice: the lifecycle
lived in a `#[cfg(feature = "web")]` module, so it could be neither tested nor
reasoned about mechanically.

`services/web-ui/src/ws/driver.rs` is new and **not** feature-gated. It holds
the whole connection lifecycle over plain `Stream`/`Sink` bounds and its own
`Incoming` type instead of `gloo_net::Message`, so it compiles and tests on the
host. `socket.rs` is now pure translation — its header says so, and says why
adding logic back there is a regression.

- **W-BL1** is fixed by an explicit end-of-stream sentinel
  (`Incoming::Closed`, appended by `with_close_sentinel`). Termination no
  longer depends on gloo-net emitting `CloseEvent` before `ConnectionClose`.
- **T-BL4** is closed by 8 host tests covering subscribe-on-open ordering,
  read-close, transport error, binary and malformed frames, failed subscribe
  (and that it never reports `Open`), failed ping, and that pings are actually
  written.

**Still not covered:** the reconnect *loop* itself (`use_gateway`'s backoff and
re-entry) stays in the `web`-gated file, because it is built from Dioxus hooks
and `spawn`. `driver` reports `reached_open` so the backoff decision is at
least derived from a tested value, but the loop around it is not tested. Nor is
the gloo→`Incoming` translation.

**A local `/ws` endpoint does not exist.** web-ui serves no `/ws` route, so in
the standard local rig the browser socket can never connect and the dashboard
sits at "reconnecting" — which is what every live run in this repo has actually
shown. The socket's *connected* behaviour has therefore never been observed
locally by anyone; it is exercised only in a deployed environment with an
ingress. That is a gap in the rig, not in this code, and it is why the seam
above matters more than another browser pass would.

### Note — B4-BL5: how it was closed (2026-08-02)

The fourth `Fate` the code comment had been asking for. `Fate::NotAttempted`
means *the far side would not look at this order* — a 401, a 403, a disarmed
deployment, all refused before core-api's dedup is consulted. `settle` treats
it like `ActionOutcome::Refused`: it leaves `key_may_be_live` exactly as found.

The distinction only bites on a **replay**. `Fate::Known` means "we asked and
it definitively placed nothing", which resolves the key. Mapping a 401 to
`Known` was right about *that attempt* and wrong about the ambiguous send that
made the key live — it cleared the flag and let the next Close mint fresh over
an order that might still be resting. B4-C1 through a fourth door.

Live paper run 2026-08-02: place → fill → arm → confirm → close → fill, account
left flat (0 positions, 0 open orders). The order path is unaffected; the
change is confined to how a settled outcome updates key liveness.

**The remaining four B4 items (BL1, BL2, BL3, BL4) were one refactor, not
four — done as one slice on 2026-08-02.** See the merged entry at the top of
this file and
`docs/verification/2026-08-02-close-key-lifecycle-live-paper.md`.

### Note — the 2026-08-02 panic/proxy sweep: how these were closed

Seven entries, one branch, one live paper run on a flat account
(`docs/verification/2026-08-02-panic-proxy-sweep.md`).

- **B5-BL2.** The gate collapsed "still loading" into "denied", so every
  legitimate admin got a confident red *"Admin access is required … Nothing
  here is armed"* on first paint. New `AdminGate::{Checking, Denied, Allowed}`
  and a pure `admin_gate`. **The fail-closed posture is unchanged** — anything
  that is not a positive `true` still refuses, including a fetch that errored;
  the fix is a third state, not a softer default.
- **B5-BL3.** `RequireAuth` now provides one shared
  `Resource<Result<CapabilitiesView, _>>` via
  `components::capabilities::{provide_capabilities, use_capabilities}`, consumed
  by `NavHeader`, `screens::trading` and `screens::admin_panic`. Confirmed at
  the wire: **one** `/api/capabilities` per page load, down from two. ~~The
  equivalent `GET /auth/csrf` duplication is still open~~ — **it was closed the
  same way since; corrected 2026-10-01.** `services/web-ui/src/csrf.rs:56`
  documents "The one `GET /auth/csrf` a protected page makes, shared by every
  consumer".
- **B5-BL4.** The report block now renders **above** the phrase/fire card.
- **B5-BL1a.** Two pieces of copy: the `Idle` screen says this page shows only
  a sweep fired from it and points at `admin_actions`; the in-flight banner now
  warns against navigating away, since the nav links sit live above it.
- **B5-BL7.** The `Clean` line no longer claims positions "was fully closed" —
  a claim about *fills* that the report does not carry, and which sat directly
  above a section saying the opposite about the same sweep. It now says only
  what the report supports (no open broker position **beyond dust** left without
  a stop) and redirects the fill question to the orders list. Three tests, and
  the function's doc records the `panic_all` second-broker-read dependency that
  makes even the narrower claim true.
- **P-BL2 + F-BL6.** All seven plain GET proxies now go through one
  `api::forward_get_json`, which is also the single place the error-hygiene
  convention is decided — the opaque form won, closing F-BL6's second bullet.
  F-BL6's first bullet (the undocumented status-chip capitalization) turned out
  to have been closed by an earlier sweep; only the entry was stale. The third
  was already marked FIXED.

**Not proven live:** the `Clean` banner itself (see B5-BL9 below — the account
had ledger dust, so the sweep reported `Unprotected`), and B5-BL2's transient,
which is now hard to reach precisely *because* B5-BL3 made capabilities resolve
in parallel with the auth check. Both are unit-tested.

### B5-BL9 — ledger dust the broker does not hold is reported as an unprotected position

**Observed live, 2026-08-02.** With the broker genuinely flat (`GET
/v2/positions` → `[]`) and the ledger carrying a `0.00000625 BTC-USD.X`
residual from crypto fee-shaving, firing the sweep produced:

```
UNPROTECTED POSITIONS
1 position(s) may be sitting with NO broker-held stop right now: BTC-USD.X.
Errors (1): [flatten] BTC-USD.X: nothing closeable
```

`fold_panic` treats **any** `close` `Err` as naked (`core-api/src/admin/panic.rs`,
and `mop_up`'s doc states the rule outright), and a 409 "nothing closeable" is
an `Err`. So an instrument that exists only as ledger dust raises this screen's
loudest alarm.

**Why it matters even though it is fail-safe.** Over-warning is the right
direction, but this is *reachable in ordinary operation* rather than
exceptional: a notional or fee-shaved crypto round trip leaves a residual every
time, so the alarm that is supposed to mean "money is exposed right now" fires
routinely with nothing behind it. That is how an operator learns to skim past
it. It also sits awkwardly against B5-BL7: the sweep took a second broker-truth
read, that read said flat, and the id stayed in `unprotected` anyway —
`apply_naked_positions` only ever **adds**.

**Why deferred:** the fix is a core-api decision, not a UI one, and "we don't
know, so it's unprotected" is a stance that module argues for deliberately and
at length. Narrowing it means deciding that a `nothing closeable` refusal
*confirmed by the post-sweep broker read* is evidence of safety rather than
absence of evidence — which is exactly the inference this codebase keeps
refusing to make elsewhere. Worth doing, worth doing on purpose.

### Note — T-BL1 / T-BL5 / T-BL6: how they were closed (2026-08-02)

`services/web-ui/src/testing.rs` renders an rsx tree to HTML in a host test via
`dioxus_ssr` + `VirtualDom`. Three entry points: `render` (plain-value props,
with each test defining a wrapper that creates the signals *inside* a
component, since a `Signal` cannot exist outside a Dioxus runtime),
`render_root`, and `render_route` (wraps `Router` with an in-memory history, so
a screen calling `use_navigator` is renderable at all). **No cost to the
shipped build** — both crates were already in the wasm normal graph.

**T-BL1's named order-path properties are now rendered and asserted**
(`components::positions_panel`): the confirm row appears on the armed
instrument and no other; the confirm quotes the *armed snapshot* rather than
the live cell, names both numbers when the ledger moves, and renders the button
`disabled`; `can_act = false` removes every mutating control **including the
confirm row** while the settled outcome survives; the retry control renders only
where the key is live. Two were mutation-checked (quoting the live cell; ungating
`confirming` from `can_act` — the second exposed a genuine hole in the first
draft of that test).

**T-BL6 is closed, and its security invariant is now structural rather than
comment-guarded.** The submit handler was one `async move` block whose first
statement had to be `evt.prevent_default()`, protected by a comment asking the
next reader not to reorder it — with the password and TOTP code in the URL bar
if they did. It is now a **synchronous** closure that reads the credentials and
returns an `async move` block, so the sync body has no `.await` available at
all: "an await slipped in front of `prevent_default`" is not a mistake this
code can express. The outcome mapping moved into a pure `login_result`, tested
for distinct copy per outcome (W-BL2's defect was two outcomes sharing one
message) and that only `Success` navigates. Plus render tests: the three named
fields, and that no input carries a rendered `value` — no credential in the DOM.

**T-BL5 is only PARTLY fixed, and the remaining half is the important one.**
`should_redirect` is extracted and tested — pending does **not** redirect
(mutation-checked), an `Err` does, fail closed — and the guard's pending render
is pinned (`Loading…`, and specifically not the protected route). What is still
uncovered is the *reactivity*: that the effect is unconditional and reads
`user_resource()` **inside** its closure. That is the half the original comment
describes and the half an ordinary refactor breaks, and reaching it needs a test
that can resolve a `use_resource` mid-render — which this harness cannot do,
because a `#[server]` function has no request context in a test. Lifting the
resolved user into a prop would make it reachable; that is a change to the
guard's shape and was not made here.

**T-BL6 was verified in a browser**, because the invariant it makes structural
is only observable there: submitting the login form with deliberately wrong
credentials left `location.href` at `http://127.0.0.1:8081/login` with an empty
`search` and no credential anywhere in the URL, and the error message rendered
(so the async half ran too). A correct login then navigated to `/` and signed
in, likewise with a clean URL. The old code would have put the password and
TOTP code in the address bar if the native submit had ever fired.

**What the harness still does not reach**, recorded so nobody reads a green
suite as more than it is: event handlers (nothing clicks), `use_resource` /
server functions, and hydration — including the Dioxus 0.7.9 hydration bug that
left every authed route non-interactive. The standing live-paper rule is
unchanged.

### Note — B5-BL5 / T-BL5: the follow-on the harness unblocked (2026-08-02)

**B5-BL5 is closed for the render half** — and the other half closed later the
same day; see "The 2026-08-02 'finish everything actionable' sweep" below.
All seven `PanicOutcome` variants are
now rendered through `crate::testing` and asserted, which needed no broken
session, non-admin, disarmed deployment or dead core-api — none of which a
paper run stages, which is why they had never been displayed. The assertions
are split along the line that matters: `SessionExpired`/`Forbidden`/
`Unavailable` must **say nothing was sent**, while `Unreadable`/`Unreachable`
must **not** say it, because their effect is unknown and claiming otherwise is
the "reads as nothing happened" failure this screen's brief bans. Plus:
`AlreadyRunning` renders `role="status"` and escapes core-api's message (this
screen's one sanctioned verbatim-server-string exception must never become
markup), and no variant renders empty.

**The other half of B5-BL5 was still open when this note was written, and
closed later the same day** — see the "finish everything actionable" sweep
below. Its status→outcome routing turned out to be entirely
`admin::panic::classify_panic_response`, which was already exhaustively
tested; what was genuinely uncovered was the transport-failure glue, now
`api::panic_transport_failure`. The `#[server]` body around it remains
untestable (no request context), which is a shared property of every mutating
proxy here, not a gap specific to this one.

**T-BL5 moved but did not close.** `RequireAuth` is now split: it does the
fetch, and a new `AuthGate` takes the resolved state as a `ReadSignal` plus an
`on_redirect` handler. That split is the point — while the redirect machinery
sat next to `use_resource(current_user)`, the only way to exercise it was to
run the real server function, which has no request context in a test.

Driven through a live signal, the effect was proven to **fire off a state
change** rather than merely at creation. At the time of this note the staleness
half — the anon → authed → anon re-fire — was still uncovered, because the
effect stopped re-running after the second transition.

**That was a harness limitation and it was fixed later the same day** (see the
"finish everything actionable" sweep below): `testing::settle` has to drain
effects *before* the render as well as after, and `AuthGate` had to take its
protected subtree as `children` instead of hard-coding `Outlet`, which made the
authed leg panic outside a `Router`. The full sequence now runs, and
reintroducing the original bug — hoisting the condition outside the closure —
fails it. **T-BL5 is closed.**

### Note — the 2026-08-02 "finish everything actionable" sweep: how these closed

Six entries, one branch, one live paper run on a flat account:
`docs/verification/2026-08-02-actionable-backlog-sweep.md`. Where an entry had
been deferred as "its own design question", the question is now answered in
code with the reasoning in the module doc — not moved to another note.

- **W-BL4.** `csrf::use_csrf_state` is a second accessor beside the collapsing
  `use_csrf_token`, reporting `Loading`/`Ready`/`Absent`. Sign out disables on
  `is_pending()` **only** — never on `Absent`, which is permanent in an
  auth-disabled deployment. Observed live as exactly `disabled → enabled`.
- **B5-BL1.** `admin::persist` keeps the last sweep in `sessionStorage`,
  session-tagged, and the screen renders it under an age banner that never
  presents it as current. **No expiry**, deliberately: dropping the entry would
  recreate the blank screen this exists to prevent. Verified across a real
  reload.
- **F-BL5.** The chip is now `v{n} {status}`, and a note appears — only when
  versions actually disagree — explaining why `/factory`'s per-version filter
  can show a different badge. Seen live on a real mixed-status strategy.
- **T-BL3.** Four extractor-level tests through `tower::oneshot`, including
  that a **malformed** body is a client error rather than silently "absent".
  **The contract is settled: the body stays optional** — the route is public
  and reachable by runbook or `curl`, and "no body" already has an unambiguous
  meaning. Tightening would swap a now-tested tolerance for an untested
  rejection.
- **B5-BL5.** `api::panic_transport_failure` extracts and tests the last
  uncovered rule (a transport failure is `Unreachable`, never `Err`). The
  status→outcome half was already exhaustive in `classify_panic_response`.
- **T-BL5.** Closed in full. `settle` now drains effects before the render as
  well as after, and `AuthGate` takes `children` rather than hard-coding
  `Outlet` (which made the authed leg panic outside a `Router`). The anon →
  authed → anon sequence runs, and reintroducing the original bug — hoisting
  the condition outside the closure — fails it.

**What remains is only what needs a decision from the operator:** R-BL3,
W-BL6, F-BL2, B5-BL9 — plus T-BL2, which cannot be closed on a paper account
that will not short.

### Note — R-BL3: how it was decided (2026-08-02)

**The operator decided retirement is not a concept on this platform right
now** — verbatim: *"no not at the moment, we can do retirement later"*. That
picks the entry's first exit: drop the tab, be honest about today's behaviour,
and leave the transition unbuilt.

`factory::types::TAB_STATUSES` is the three statuses the screen offers;
`ALL_STATUSES` stays as the **wire** vocabulary. `screens::factory` iterates
the former for both the tab strip and `next_tab`'s roving-tabindex arithmetic,
so `Retired` is unreachable by keyboard as well as unlisted.

**`StrategyStatus::Retired` itself is kept, deliberately.** core-api's
`is_known_status` still accepts `"retired"` and `strategies.status` can hold
it, so deleting the variant would mean web-ui could not *parse* a row it can
still legally be handed — turning a UI simplification into a deserialization
failure. It keeps its label and chip; it is simply not a filter you can pick.
When retirement is built, adding the variant back to `TAB_STATUSES` restores
the tab.

**Not rendered in a test, and worth knowing why:** `/factory` sits behind
`RequireAuth`, so `testing::render_route` reaches only the guard's "Loading…"
shell — the guard's `use_resource` cannot resolve in a test. Recorded in
`crate::testing`'s module doc, since it applies to every protected route. The
assertions are on `TAB_STATUSES` (which the tab loop iterates directly) and on
`next_tab`.
