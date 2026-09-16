# Untraded bars reach the backtest interpreter (#104)

## Claim

`tools/backtester/src/engine.rs` `continue`d past a zero-volume bar before
`engine.on_bar`, while the comment above it said "Indicators still see the
bar". The live runtime (`services/bot-runtime/src/driver.rs:293`) filters
nothing: every bar goes through `on_bar`. So a series with untraded bars
produced SMAs, z-scores and `bars_held` in the backtest over a different series
than live. Verified against main at 62e0b84 by reading both loops.

## Fix

A zero-volume bar still fills nothing, and whatever is queued stays queued for
the next traded bar. The bar is marked (equity, day start, peak, trailing high)
and goes through `on_bar` exactly as live, with a context built the same way.
Its intents are APPENDED to the queue: live submits each intent as it is
decided, and an unfilled order is not withdrawn because a later decision
followed it.

## What live does with an unfilled entry -- and #154

Reviewed before choosing the model above. Live has no pending-order concept:

- `driver.rs:244` builds `ctx.positions` from `GET /positions`, which is
  `list_positions()` at the broker (`core-api/src/submit/http.rs:211`); open
  orders are not in the context.
- `interpreter.rs:268` drops `position_track` when the context shows no
  position, and the entry arm (`interpreter.rs:340-345`) runs again.
- `RsiThreshold` / `ZscoreReversion` entries are level-triggered
  (`signals.rs:103`, `:153`); `Enter` is a fresh market order with no
  per-decision dedupe (`sink.rs:303`).

So live CAN enter twice while its first entry is unfilled, most plausibly on an
extended-session entry that core-api turns into a resting limit. That is filed
as #154. It is not fixed in the interpreter here: the context carries no open
orders, and keeping the track without one would break the "position closed
elsewhere / stop filled" reconciliation the same line exists for. Not small, not
safe inside this PR.

The backtester therefore models it rather than suppressing it. An earlier
revision of this PR warmed indicators instead of calling `on_bar` while an
intent was queued; that was a backtest-only path, dropped.

## Evidence

- `an_untraded_bar_still_moves_the_signals`: closes 10,10,12(untraded),11.4.
  Before: FAILED, no position (the interpreter saw 10,10,11.4). After: the
  cross is decided on the untraded bar and fills at 11.4.
- `a_decision_waits_through_an_untraded_bar_and_fills_once`: a cross entry
  waits through two untraded bars and fills once at 13 (an edge signal does not
  re-fire).
- `an_unfilled_entry_is_entered_again_on_a_level_signal_as_live_does_154`: RSI
  entry decided, next bar untraded, the interpreter enters again as live would;
  both fill, marked equity 112,500 (one entry would read 106,250). Linked to
  #154: when the interpreter is fixed, this test changes with it.
- Mutation: replacing the append with an overwrite fails both queue tests.
- `cargo test -p backtester` green; workspace clippy `-D warnings` and
  `cargo fmt --check` clean.

No golden fixture or determinism test moved; none contains an untraded bar.
