# Untraded bars reach the backtest interpreter (#104)

## Claim

`tools/backtester/src/engine.rs` `continue`d past a zero-volume bar before
`engine.on_bar`, while the comment above it said "Indicators still see the
bar". The live runtime (`services/bot-runtime/src/driver.rs`) filters nothing:
every bar goes through `on_bar`. So a series with untraded bars produced SMAs,
z-scores and `bars_held` in the backtest over a different series than live.
Verified against main at 62e0b84 by reading both loops.

## Fix

A zero-volume bar still fills nothing. It is now marked (equity, day start,
peak, trailing high) like any other bar and then:

- nothing queued: `on_bar` exactly as live; its intents queue for the next
  traded bar;
- a decision still queued: `engine.warm` only. Live, that order would already
  have filled; asking the interpreter to decide against a context without the
  fill risks a second entry, and overwriting the queue would lose the first.

## Evidence

- `an_untraded_bar_still_moves_the_signals`: closes 10,10,12(untraded),11.4.
  Before: FAILED, no position (the interpreter saw 10,10,11.4, crossed late, the
  decision never filled). After: the cross is decided on the untraded bar and
  fills at 11.4.
- `a_decision_waits_through_an_untraded_bar_and_fills_once`: entry queued, two
  untraded bars, fills once at 13 with a single 25% qty. Mutation: making the
  untraded branch always call `on_bar` fails this test (the queued entry is
  overwritten and never fills).
- `cargo test -p backtester -p agent-runner -p core-api -p promote -p spec-engine`
  green; workspace clippy `-D warnings` and `cargo fmt --check` clean.

No golden fixture or determinism test moved; none of them contains an untraded
bar. A backtest over data that does contain them will now report different
(live-faithful) decisions.
