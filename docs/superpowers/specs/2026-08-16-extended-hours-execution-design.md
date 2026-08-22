# Extended-hours execution — design pass

**Status:** SUPERSEDED in part. Written 2026-08-16 as design only; most of its
phase 1 was built afterwards. Read this document for the *reasoning* — why exits
come first, why entries cannot be guarded — and read
`2026-08-21-extended-hours-execution-spec.md` for what is actually built and
what remains.

**Two claims below are now known to be wrong.** An extended spec "cannot be
activated" — it can, and has been able to for some time. And "a position opened
in an extended session cannot be guarded at all" — a `stop` placed out of hours
is ACCEPTED and rests GTC, becoming effective at the next regular open
(measured on the account 2026-08-21, 16:02 ET). The true statement is that it
cannot be guarded *during* the extended session. That correction changes the
entries decision materially; see R5 in the spec.

A spec can now declare `schedule.sessions: extended` and be backtested on
04:00–20:00 ET bars with per-session friction. It cannot be *activated*:
activation returns 409 naming the reason. This document is about removing that
refusal, and it opens with the finding that decides everything else.

## The constraint that shapes the design

Read from Alpaca's own documentation, not recalled:

| | Extended hours |
|---|---|
| `limit`, TIF `day`/`gtc` | accepted (`extended_hours: true`) |
| `market`, `stop`, `stop_limit` | rejected |
| `bracket` / `oco` / `oto` | rejected — "`extended_hours` must be 'false' or omitted" |
| trailing stop | "will not trigger outside of the regular market hours" |
| a resting stop from RTH | triggers on regular-session trades only |

Two consequences, and the second is the real problem.

**Bots cannot place their orders.** `bot-runtime` emits `market` orders
(`sink.rs` hardcodes it). Every extended-hours order must be a limit.

**A position opened in an extended session cannot be guarded.** CLAUDE.md
principle #6: *every bot position is guarded by bracket/OCO orders held at
Alpaca; never in-memory "mental stops."* In an extended session there is no
broker-side instrument that can do that. A bracket is refused outright. A
standalone stop is refused. A stop left resting from the regular session does
not trigger on extended-hours prints. So between an extended-hours entry and
the next regular open — up to about 13 hours for an after-hours entry, longer
over a weekend — the only thing standing between the position and a gap is a
mental stop, which is the exact thing principle #6 exists to forbid.

This is not a gap in our implementation. It is the venue's behaviour, and no
amount of code removes it.

## What that rules out

Any design where a strategy **opens** a position in an extended session either
violates principle #6 or requires the operator to relax it deliberately for a
bounded case. That is a decision for the operator, not for this document, and
it is written up as an open question below rather than assumed either way.

## Recommendation: exits first, entries as a separate decision

**Phase 1 — an extended-sessions strategy may only REDUCE or FLATTEN a
position it already holds.** Entries stay in the regular session.

This is worth building on its own merits, not as a stepping stone:

- It is where most of the value is. The reason to want extended hours on a
  leveraged inverse ETF or a large-cap is reacting to an earnings gap or an
  overnight move — *getting out*, not getting in.
- **It cannot create an unguarded position.** The position was opened during
  regular hours with its broker-held bracket. An extended-hours exit either
  fills, ending the exposure, or does not, leaving exactly the state that
  already existed.
- The failure mode of an unfilled order — the whole reason this is hard — is
  benign here. An unfilled exit leaves a position that is still bracket-guarded
  and will be re-evaluated on the next bar.

Phase 2 (entries) needs the principle-#6 question answered first, and should
not be designed until it is.

## Phase 1, in detail

### Order construction

One bar, one order, no resting across bars:

- **Type:** `limit`, `extended_hours: true`, TIF `day`.
- **Price:** marketable through the touch by a configured offset —
  `bid × (1 − offset_bps)` to sell, `ask × (1 + offset_bps)` to buy back a
  short. A limit *at* the touch in a thin book is a limit that does not fill;
  the offset is what makes it an exit rather than a hope. Configurable, with a
  default wide enough to cross a typical extended-hours spread.
- **Size:** the existing `close::closeable_side_qty` clamp —
  `min(abs(ledger), abs(qty_available))`. That clamp is what fixed B4-C1 and it
  applies unchanged.
- **Idempotency:** the persisted `(instrument_id, action)` close key from
  B4-BL1..BL4, reused as-is.

### The unfilled order

**Cancel at the end of the bar; re-decide on the next one.** No order outlives
the bar that produced it.

This is the decision that keeps everything else simple. The alternative —
letting an order rest while the next bar's evaluation runs — creates a state
the interpreter has never had to model: a decision made while a previous
decision is still in flight. Cancel-and-re-decide means the live loop's state
at each bar is what it has always been.

A partial fill is kept; the remainder is cancelled with the rest. The ledger
and FIFO attribution already handle partials.

### Protection while the exit is working

The subtle part, and the one to get right.

The position's bracket is **left in place** while the extended-hours limit
works. That is safe *specifically because* stops do not trigger outside regular
hours: the bracket's stop leg cannot fire in the window where the limit is
live, so there is no double-exit race of the B4-C1 shape.

Two boundaries need handling, and both are real:

1. **The limit fills.** The position is gone and the bracket is now orphaned —
   protection for something that no longer exists. The existing reconcile sweep
   already cancels orphaned protective orders; this must be verified against it
   rather than assumed, because an orphaned stop that later triggers opens a
   *new* position in the opposite direction.
2. **09:30 arrives with the limit still working.** The bracket's stop becomes
   live again while our limit is also live. Now both can fill. The extended
   limit must be cancelled **before** the regular open — not at it — and the
   cancel must be confirmed before the session's first print. A cancel that
   fails must halt further action on that instrument and be surfaced, not
   retried silently.

### Backtest parity

Principle #8: a spec must produce identical decisions in backtest and live.
Today the backtester fills exits at bar prices with no notion of a limit that
misses. Phase 1 requires it to model the same rule the live loop follows: an
exit priced through the touch fills if the bar traded through it, and otherwise
does not fill and is re-decided next bar. Without that, an extended strategy's
backtest and its live behaviour diverge exactly where the design is most
delicate — and the divergence would favour the backtest, which is the
direction that loses money.

The volume gate shipped in `dd7c022` is a floor here, not a fill model.

### What the spec says

Nothing new. `sessions: extended` already means "this strategy may act outside
regular hours"; phase 1 defines *acting* as reducing or flattening. If phase 2
ever allows entries, that is a behaviour change for existing extended specs and
would need its own field rather than silently widening this one.

### Authorization

Bots still never set `extended_hours` on the wire. core-api **derives** it:
a service-principal order gets the flag when the strategy's *active* version
declares extended sessions and the order reduces an existing position. The
operator's admin-gated activation is the request — which is what "only if I
request" means for a bot, and it keeps the wire rule ("bots cannot set it")
literally true rather than qualified.

### The activation guard

Relaxes from "extended specs cannot be activated" to "extended specs are
activatable once the runtime implements exits-only", and its refusal message
changes with it. The guard's control test — a regular spec still activates —
stays.

## Open questions for the operator

1. **Does principle #6 bend for extended-hours entries, and if so how?** The
   honest options are: never open in extended hours (phase 1 forever); open
   only with size small enough that the worst realistic gap sits inside the
   daily-loss kill, accepting that this is *bounded risk*, not *broker-held
   protection*; or open and accept an unguarded window. This is the decision
   phase 2 waits on, and it is a risk-appetite question, not a technical one.
2. **How wide should the marketable offset be?** It is the difference between
   an exit and a wish. It wants measuring against real extended-hours spreads
   for the instruments in the registry, not guessing.
3. **Should the same limit-order machinery be used during regular hours?** Bots
   pay market-order slippage today. The unfilled-order lifecycle is the same
   work; if the answer is yes, this stops being an extended-hours feature and
   becomes a general execution improvement that pays for itself whether or not
   an extended strategy ever passes the gate.

## Sizing

Four slices, each with a live paper run, on the one order path:

1. Limit orders from `bot-runtime` with cancel-at-bar-end — regular hours
   first, where the bracket still works and mistakes are cheapest.
2. Backtester parity for the same fill rule.
3. Extended-hours exits: derived authorization, the two boundary cases above,
   the orphaned-bracket check against the reconcile sweep.
4. Relax the activation guard; verify end-to-end on paper in a real
   extended session.

Slice 1 is independently useful and is the natural place to start regardless of
what is decided about entries.

## Not a reason to start today

Nothing currently needs it. No strategy has passed the gate under honest terms
since 2026-08-14 — 415 rejections against 12 approvals that predate the
current thresholds — and the factory authors regular-session specs only. The
demand signal for this work is an extended spec that passes the gate when its
regular twin does not. Until then the refusal is enforced rather than
remembered, so waiting costs nothing and hides nothing.
