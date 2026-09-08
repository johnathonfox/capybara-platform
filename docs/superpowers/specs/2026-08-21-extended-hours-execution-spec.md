# Extended-hours execution — implementation spec

**Follows** `2026-08-16-extended-hours-execution-design.md`, which is a design
pass written when nothing was built. **Most of its phase 1 has since been
built.** This document reads the code as it stands on 2026-08-21, says what
exists, and specifies only what is genuinely left.

Read the design doc for *why* exits come first and entries do not. Do not read
it for *what is built* — its status line is stale, and so is `F-3` in
`docs/BACKLOG.md`.

## The record is stale, and in the unsafe direction

`docs/BACKLOG.md`'s Open table says an extended spec "**cannot be activated**:
Activation refuses it by name." That is false. `strategy_registry::http::activate`
activates it, logs a WARN, and grants out-of-hours exit flow
(`services/core-api/src/strategy_registry/http.rs:516-544`).

An operator reading the backlog today would conclude extended hours are off.
They are on, for exits, the moment an extended spec is activated. Nothing is
currently active with `sessions: extended`, so nothing is trading out there —
but the guard is the activation decision, not a refusal, and the documentation
disagrees with the code about which. **Correcting both files is slice 0**, and
it comes first because every other item here is judged against it.

## What exists today

Verified by reading, not recalled. Each row was confirmed at the cited site.

| Capability | Where |
|---|---|
| `schedule.sessions: regular \| extended` | `contracts::spec::Sessions`, `AnySpec::equity_sessions()` (`crates/contracts/src/spec.rs:230`) |
| Session predicates, one shared DST/weekday window | `common::session::{is_us_regular_hours, is_us_extended_hours}` (`crates/common/src/session.rs:105,136`) |
| Per-session backtest friction | `FillConfig::for_bar` (`tools/backtester/src/fills.rs:52`), gate default 25 bps |
| Extended close limit price, through the touch, penny-rounded | `close::extended_close_limit_px` (`services/core-api/src/submit/close.rs:58`) |
| Offset config, clamped to the gate figure | `close::{extended_close_offset_bps, clamp_offset_to_gate}`; `CLOSE_EXTENDED_OFFSET_BPS` |
| Extended exit on the one order path | `submit::http::extended_close_leg`, reached by `POST /positions/{id}/close` |
| Derived authorization (bots never set the flag on the wire) | `may_close_in_extended_session` + `strategy_registry::db::active_extended_sessions_covering` |
| Entry refusal outside RTH | `driver::may_open_position` (`services/bot-runtime/src/driver.rs:152`) |
| Bot exits route through the same close endpoint | `sink.rs` `OrderAction::Exit` → `close_position` |
| Activation permitted, WARN-logged | `strategy_registry::http::activate` |

So the design's phase 1 — *an extended strategy may only reduce or flatten* — is
implemented end to end, for manual and bot callers alike, with the
authorization model the design proposed.

## What remains

Seven items. R1, R6 and R7 are not in the design doc; they were found reading
the code for this spec. **R1 and R6 are now done** (`9a6f6f7`, `2f3a98d`) —
kept here with their reasoning because the rest is judged against it.

### R1 — the unprotected window is unbounded in an extended session — FIXED `9a6f6f7`

The sharpest of these, and reachable today by activating an extended spec.

Trace one bot exit at 05:00 ET:

1. Engine decides `Exit`. `sink.rs` takes the `Protection::Attached` arm, which
   deliberately does **not** pre-cancel, and calls `close_position`.
2. The bracket's resting legs reserve the shares, so `qty_available` is 0.
   `close::balance_is_reserved` fires and the handler **cancels the bracket**,
   then re-reads availability.
3. `extended_close_leg` returns a price, so the close goes out as a
   `limit`, `extended_hours: true`, TIF `day`.
4. The limit does not fill — which is the entire premise of a thin book.

The position now has **no broker-held protection and a resting limit**. The
sweep cannot rescue it: `protective_order_id` was cleared by the cancel path so
the row *is* a candidate, but the resting limit reserves the balance, so
`position_qty_available` reads 0, `protective_qty` zeroes the order, and the
sweep logs "nothing available to protect" on every pass.

The code comment at the cancel site says *"The position is briefly unprotected
between the cancel and the close."* In regular hours that is true — the close is
a market order and the window is seconds. **In an extended session the close is
a limit that may never fill, and the window is the rest of the session.** The
comment's premise does not survive the move out of hours.

An after-hours exit is bounded by 20:00, when a TIF-`day` order expires and the
sweep can re-arm. A **pre-market** exit is not: it runs into 09:30, which is R2.

### R2 — the 09:30 boundary is unhandled

The design named this and nothing implements it. There is no session-boundary
cancel anywhere in the tree.

Two states can reach the regular open: a position with no bracket (R1), and an
unfilled extended limit that may or may not still be live. Which of those two
Alpaca produces is **not known and must not be assumed** — the design asserts
the order stays live and competes with a re-armed stop, but that is a claim
about vendor behaviour that no one here has measured.

**Experiment, before any code:** in a pre-market session place an
`extended_hours: true`, TIF `day` limit far from the touch so it cannot fill,
then read `GET /v2/orders/{id}` at 09:29:59 and again at 09:31. Record whether
the status is `new`, `canceled`, or `expired`, and whether `extended_hours`
still reads true. Both outcomes are survivable; they need different code, and
guessing picks the wrong one half the time.

### R3 — the limit that misses — NARROWED, and mostly retracted

Originally written as "the backtest always exits and the live loop may not."
Sizing it for implementation showed that is largely wrong, and the correction
matters more than the finding did.

Live, the exit limit is priced off the touch **at submission** — right after the
bar closes, so ≈ the next bar's open — and it is priced THROUGH the touch, i.e.
marketable. It therefore fills at ≈ that open. The backtester already fills a
signal exit at `fill_bar.open` with adverse slippage. **Those two agree**, and
since the live offset is now 15 bps against the gate's 25 the backtest charges
MORE than live pays, which is the safe direction.

The miss that does exist — the bid moving away between reading the quote and the
order arriving — is a sub-second effect. Bar data cannot represent it, and a
model built on `fill_bar.open` would fill every time, which is what the
backtester already does. Building it would have been decoration.

What remains genuinely true is R7, which sizing this uncovered.

### R7 — the backtest gives an extended spec protection live cannot — FIXED

Found 2026-08-21 while sizing R3, and it is the whole of what R3 claimed to be.

An extended-session run processes extended bars — that is what
`FillConfig::for_bar` exists for. `resolve_exit` then resolves `StopLoss` and
`TrailingStop` against those bars like any other, filling at the level.

**Live, a stop cannot fire out there at all.** Alpaca refuses `stop` and
`stop_limit` with `extended_hours`, and a stop resting from the regular session
triggers on regular-session prints only; a trailing stop is documented as not
triggering outside regular hours. This is the same venue constraint that makes
extended-hours *entries* impossible to guard — the design doc states it plainly
— but its consequence for the BACKTEST was not followed through.

So for every extended bar, the backtester credits the strategy with a protective
exit the live loop could not have taken. That is not a slippage
mis-estimate; it is a stop that saved the position in simulation and would not
have existed in reality. It flatters exactly the scenario an extended strategy
is bought for — the overnight gap — and it flatters it in the direction that
loses money.

**The modelling choice is settled, and it was never really a choice.** This was
written as "defer the stop to the regular open, OR re-express it as a limit the
live loop would place, and someone must decide." Observing the account settles
it: a stop does not vanish out of hours, it **defers**. Measured 2026-08-21 at
18:01 ET, after the close, on the bot's own `SOXL` position — the bracket's day
legs had expired/cancelled at 16:00, the `F-7` sweep re-armed a standalone
`stop` at 115.81, and that order sits `accepted` right through the extended
session. It is live the whole time; it simply does not trigger on extended
prints, and becomes effective again at 09:30.

So the honest backtest model is a description of the venue, not a policy: an
extended-session stop **does not fill on an extended bar**, and resolves at the
regular open against the price the position actually reopens at. Carrying the
position through the gap at true exposure IS what happens. The other option —
re-expressing the stop as a limit — would be inventing behaviour, and it cannot
work anyway: a resting sell limit fills when price RISES to it, so no limit
shape expresses "sell if it falls". That is what stop orders are for and why
their absence out of hours cannot be papered over.

**Implemented.** `resolve_exit` now returns `Option<Fill>`; a broker-held leg on
an extended bar returns `None`, the position stays open at its true exposure,
and the interpreter re-decides on the next bar.

The rule turned out to be broader than "stops do not trigger". It is that **an
order without `extended_hours: true` does not execute out there at all** — so a
bracket's resting take-profit limit defers exactly as its stop does. `Signal` and
`TimeStop` are exempt: the live loop submits those itself as explicit
extended-hours limits, and a halt flattens with `Signal`, so deferring it would
leave a halted strategy holding a position it was ordered to drop.

Gated on `extended_slippage_bps` being set, which marks an extended-session
equity run — crypto trades the same wall-clock hours with no session and a
regular spec never evaluates an out-of-hours bar, so both are untouched. All 58
pre-existing fill tests pass unchanged, and a no-regression test pins it.
Mutation-confirmed: inverting the session predicate fails the suite. Nothing is currently active with `sessions: extended`, so nothing
is exposed meanwhile — and the promotion gate is the one place a wrong model
would be laundered into an approval.

R3's limit-miss model and this share one signature change — `resolve_exit` must
be able to answer "no fill" — so they should be built together.

### R4 — PARTLY VERIFIED 2026-09-08 (operator path); bot path still open

`docs/verification/2026-09-08-f3-extended-session.md`. Run in a real
16:00–20:00 ET session on paper, through `POST /orders` on the armed k3d stack.

Proven: an operator extended-hours entry fills (`AAPL.US` 1 @ 316.21,
`extended_hours=True`) and the ledger matches the broker to the cent; the exit
routes as an extended limit and fills (316.12); `expires_at` is 20:00 ET
whatever phase the order was placed in (a THIRD measurement); and the expiry
sweep FINDS an operator's stale order and declines it —
`ExpiryStats { expired: 1, ours: 0, canceled: 0, errors: 0 }`, first at 301s
against the 300s bound, the order still `new` at 451s.

That last line is the load-bearing one: `expired: 1` rules out the sweep simply
never having looked, which a bare "the order survived" could not.

Still open, and NOT closed by that run:

- the `ours > 0` branch — the sweep cancelling a BOT's stale extended order by
  id. Needs an activated `sessions: extended` spec. Bots cannot set the flag on
  the wire (403 for `ROLE_SERVICE`) but core-api derives it for service
  principals in `route_entry_to_extended_session`, so these orders do exist.
- the re-arm after a missed exit (slice 1's acceptance) — the orders in that
  run carried no protective leg.
- R2's 09:30 boundary. **An after-hours session cannot test it**: an extended
  `day` order placed at 16:13 expires 20:00 the SAME evening, so nothing rests
  to the next open. That experiment needs a pre-market (04:00–09:30)
  placement, as this spec already specifies.

This item used to read "`grep -rl extended docs/verification/` returns nothing.
Every extended-hours claim in this repo is currently a claim about code, not a
measurement." That is no longer true.

### R5 — entries: the blocker is misstated, and the real question is different

**The design doc's central claim is factually wrong.** It says nothing
broker-side can guard a position opened in an extended session, and that is what
refuses entries. Measured on the account 2026-08-21:

```
type=stop  status=accepted  tif=gtc  stop=115.81
extended_hours=False  submitted=2026-08-21T20:02:26Z   (16:02 ET — after hours)
```

The `F-7` sweep placed that itself, two minutes into the after-hours session,
and Alpaca **accepted** it. A stop can be placed out of hours. It rests, it is
GTC so it survives the weekend, and it becomes effective at the next regular
open. What is true is narrower: nothing can guard the position *during* the
extended session, because no stop triggers on extended prints.

So an extended-hours entry is not unguardable. It is **unguarded until 09:30**,
which is the same state as any position held overnight — a state this platform
enters every single night and principle #6 evidently tolerates.

The machinery exists too. `Protection::PostFill` — enter, then place a
standalone stop once the fill lands — is exactly this shape, and it runs in
production for crypto because Alpaca refuses crypto brackets. `to_alpaca_body`
is already asset-class aware (crypto gets `stop_limit`, equity a plain `stop`).
And the usual objection to PostFill, the unguarded window between fill and stop,
is **free out of hours**: no stop could have fired in that window anyway.

**So the question is not "does #6 bend". It is: how much protection does an
overnight stop actually provide on the instruments we trade?** That is
measurable, and the answer is uncomfortable.

Overnight gaps, `open` vs previous `close`, two years of SIP daily bars to
2026-08-20:

| Symbol | p50 | p5 | p1 | worst | nights worse than −3% |
|---|---|---|---|---|---|
| `SOXL` | +0.45% | −8.41% | −14.44% | −21.53% | **18.5%** |
| `SOXS` | −0.36% | −9.21% | −15.01% | −19.69% | **25.7%** |
| `AAPL` | −0.02% | −1.48% | −4.48% | −9.45% | 1.6% |
| `MSFT` | +0.03% | −1.58% | −3.19% | −8.64% | 1.4% |
| `SPY` | +0.09% | −1.03% | −2.10% | −3.99% | 0.6% |

**On the two instruments the bots actually trade, an overnight stop is close to
decorative.** A 3% stop on `SOXL` is gapped through on nearly one night in five;
on `SOXS`, one in four. The 1-in-100 night is −15%. Whatever an extended-hours
entry gives up, it is not much protection that existed in the first place — and
that conclusion cuts the other way too, at the *current* system: see
`F-11` in `docs/BACKLOG.md`.

**Recommendation — a measured per-instrument gate, not a blanket policy.**
Permit extended-hours entries where an overnight stop is still meaningful and
refuse them where it is not. Concretely: refuse when the instrument's p1
overnight gap exceeds the spec's `stop_loss_pct` by more than some factor, which
excludes the leveraged ETFs and admits `SPY`/`AAPL`/`MSFT` on today's numbers.
The alternative — sizing so the p1 gap sits inside the daily-loss kill — is also
defensible and composes with it.

The operator decision that remains is narrow and worth stating in these terms:
*given that an overnight stop on a 3x ETF is jumped 18% of nights anyway, is an
extended-hours entry on a NON-leveraged name an acceptable risk?* That is a very
different question from the one the design doc posed.

**Unverified, and it gates any of this:** that a stop placed during an extended
session actually TRIGGERS correctly at the next regular open. It is `accepted`
and resting; nobody here has watched one fire. Observe it before building
anything on it.

### R6 — the offset clamp compares two different quantities — FIXED `2f3a98d`

`clamp_offset_to_gate` states its invariant as *"the live offset may never
exceed what the gate charged."* That is not what it enforces.

- The **gate** charges `slippage_bps` against a **bar price** — `slip()` is
  applied to `fill_bar.open` or to the stop/take-profit level
  (`fills.rs:67,180,319`).
- The **live** offset prices through the **touch** — `bid × (1 − bps)` to sell.

These are measured from different reference points. In a thin extended book the
bid can sit far below the last print the bar reports, so a fill at
`bid × (1 − 25bps)` can cost much more than 25 bps against the reference the
backtest charged against. The clamp is a comparison of two parameters, not of
two costs, and the reassurance in its doc comment does not follow from it.

This is the *never trust stated numbers — recompute from geometry* lesson, and
it is currently sitting inside a helper whose whole purpose is to be the
trustworthy one.

**Measured 2026-08-21 (see below): the gap is real and it is about 4 bps at the
median, 9 bps in the tail.** On `SOXL`+`SOXS` in extended sessions the cost of a
crossing sell against the mid is `half-spread + offset` = 28.6 bps median and
33.6 bps at p95, against the 25 bps the gate charged. So live is the optimistic
side today — the direction that loses money — but by a modest margin rather than
an order of magnitude.

The fix is now a parameter change, not a modelling change: see the
recommendation below. The clamp's comment must still be corrected to state the
invariant it actually holds.

## The invariant

Everything above serves one property, and it is what the slices are tested
against:

> **At every regular-session open, every bot-held equity position is either flat
> or guarded by a broker-held stop, and no bot exit order rests across a session
> boundary.**

Stated this way it is checkable at 09:30 from broker truth alone, without
reading our own metadata — which is the shape `F-7` taught us to prefer.

## Slices

Each ends with a live paper run. None is done on a green suite.

**Slice 0 — correct the record.** `docs/BACKLOG.md`'s `F-3` row and the design
doc's status line. No code. First, because it is the one item where the
documentation actively misleads about what is armed.

**Slice 1 — bound the exit window (R1).**
Persist the exit order's id against `(instrument_id, action)` — the close-key
store from `B4-BL1..BL4` already holds exactly this shape — and cancel that
order, **by id and never symbol-scoped**, at the start of the next bar's
evaluation, before the engine decides. Symbol-scoped would also kill a bracket
the sweep had just re-armed.

Then the position is either filled-and-flat or freed-and-re-armable, and the
sweep does the rest. The bot's per-bar state is what it has always been, which
is the property the design wanted from "no order outlives its bar".

*Testable in regular hours*, and it should be tested there first: force a close
to a limit priced away from the market, confirm it rests, confirm the next bar
cancels it by id, confirm the sweep re-arms a bracket. Cheap, same-session, and
it exercises the whole lifecycle without waiting for 04:00.

Acceptance: after a missed exit, a bracket is back within one sweep interval,
and the cancel names one order id.

**Slice 2 — the session boundary (R2).** Run the experiment above first; write
the answer into the spec. Then a hard pre-open deadline — cancel any resting bot
exit at 09:25 ET regardless of what the bar loop is doing, so the sweep has
several passes before the open. A cancel that fails must halt further action on
that instrument and surface, never retry silently.

Acceptance: the invariant holds at 09:30, checked against broker truth.

**Slice 3 — backtest parity (R3, R7) — DONE.** `R6 is DONE` (`2f3a98d`): the offset is
measured and applied at 15 bps and the clamp's claim is corrected. What is left
is the fill model, and R7 makes it bigger than it looked. `resolve_exit` gains
a "no fill" answer, used for two things: an exit priced through the touch fills
only if the bar traded through it, and a stop on an extended bar does not fill
at all — it defers to the regular open, which is what the broker actually does
(see R7). Both change every extended backtest. No longer blocked on a decision.

Acceptance: the same spec, same bars, produces the same exit decisions in
backtest and in the live loop — the determinism test extended to cover a miss.

**Slice 4 — live verification (R4).** A real extended session, on paper, with a
position opened during regular hours: prove the exit routes as an extended
limit, prove the re-arm, prove the boundary. Write the record to
`docs/verification/`. Only then does `F-3`'s exit half close.

**Phase 2 — entries.** Blocked on R5. Not designed here.

## Open questions for the operator

1. **Given that an overnight stop on a 3x ETF is gapped through ~18% of nights
   anyway, are extended-hours entries acceptable on non-leveraged names?**
   Reframed from "does principle #6 bend" — see R5, which shows the original
   blocker is misstated and measures what protection is actually at stake.
2. **Is 25 bps the right offset?** ~~Nobody measured it.~~ **Measured — see
   "The offset, measured" below. Recommendation: lower it to 15 bps.** What is
   left for the operator is to accept or reject that number, and to decide
   whether the event-day tail (unmeasured) argues for keeping the wider value.
3. **Should bots use limit orders during regular hours as well?** Slice 1 builds
   the entire unfilled-order lifecycle. If the answer is yes, this stops being
   an extended-hours feature and becomes a general execution improvement that
   pays for itself whether or not an extended spec ever passes the gate.

## The offset, measured

**Method.** 36,426 SIP quotes: 5 registry equities (`SOXL`, `SOXS`, `AAPL`,
`SPY`, `MSFT`) × 3 trading days (2026-08-18/19/20) × 13 one-minute samples per
day, spread across pre-market (04:00–09:30 ET), regular hours as a control, and
after-hours (16:00–20:00 ET). SIP, not IEX — IEX carries under 1% of pre-market
volume and would have reported a fictitious book.

**Spreads, in bps against the mid:**

| Session | median | p75 | p95 |
|---|---|---|---|
| Pre-market | 4.2 | 8.2 | 14.4 |
| Regular (control) | 2.1 | 4.1 | 7.7 |
| After-hours | 4.5 | 10.8 | 17.3 |

Extended spreads are about **2× regular**, pooled — narrower than the "multiples
of" the design assumed, and strongly symbol-dependent: `SOXL` widens only 1.4×
(5.8 → 8.1) while `SOXS` widens 5× (2.2 → 10.8). `SPY` is effectively free out
of hours at 0.7 bps; the leveraged ETFs the bots actually trade are the wide
ones, which is the unlucky direction.

**What actually sets the offset** is not the spread — a sell priced *at* the bid
already crosses. It is how far the bid can fall between reading the quote and
the order arriving, because an offset smaller than that leaves the limit resting
above the new bid. On `SOXL`+`SOXS` in extended sessions:

| Horizon | p50 | p95 | p99 |
|---|---|---|---|
| ~2s | 0.0 | 6.4 | 12.8 |
| ~5s | — | 10.3 | 16.3 |

**Recommendation: `CLOSE_EXTENDED_OFFSET_BPS` = 15, and leave the gate at 25.**

- 15 bps covers the p99 adverse move at a 2-second flight (12.8) and the p95 at
  five seconds (10.3), so the limit still crosses in all but the tail.
- It puts the cost against the mid at **18.6 bps median / 23.6 p95 — both under
  the 25 bps the gate charges.** That makes the backtest the pessimistic side,
  which is the whole point of R6, and it does so by *lowering* the live cost
  rather than by charging the gate more.
- The current 25 bps is roughly double what the measurement requires and is what
  pushes live cost above the gate.

**Caveats, stated rather than buried.** Three ordinary days. No earnings, no gap,
no halt — and reacting to exactly those events is the reason to want extended
hours at all, so the tail that matters most is the tail this did not sample.
`AAPL` and `MSFT` after-hours had only ~200 quotes each; treat those two rows as
indicative. The adverse-move figure is computed from the next quote at least N
seconds later within the sampled minute, so it is an approximation of flight
time, not a measurement of our own latency.

## Non-goals

- Alpaca's overnight session (20:00–04:00). It spans two calendar days, which
  `common::session`'s predicate cannot express without becoming a different
  shape.
- Crypto. It has no session; `extended_close_leg` returns `None` for it and
  should keep doing so.
- Extended-hours *entries* in this pass. See R5 — the blocker is now measured
  rather than assumed, and the design work is scoped there.

## A standing rule this work inherits

Any new limit-price path must round to the penny before it reaches Alpaca.
`extended_close_limit_px` already does (`round_dp(2)`). This is not theoretical:
on 2026-08-21 an unrounded bracket leg refused **47 consecutive** bot entries
with `42210000` and went unnoticed for two days, because a refused submission is
just a row (`F-10`).

## Why this is worth doing now, and why it was not before

The design doc closed with "nothing currently needs it" — no extended spec had
passed the gate, so the refusal was enforced rather than remembered and waiting
cost nothing.

That reasoning no longer holds, for one reason: **the refusal is gone.** An
extended spec is activatable today, and R1 says the first exit it takes
out of hours cancels its own protection and may leave it unguarded into the
regular open. The demand signal is no longer "an extended spec that passes the
gate" — it is that the guard came off while the failure mode it was guarding
against is still live.

Slice 0 costs minutes. Slice 1 is the one that matters.
