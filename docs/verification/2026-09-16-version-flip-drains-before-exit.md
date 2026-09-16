# A version flip drains in-flight orders before exiting (#107)

## Claim

Verified against main at 62e0b84. `services/bot-runtime/src/main.rs` spawned
the active-pointer watcher, and when `active_watch::watch` returned it called
`std::process::exit(0)` directly. `HttpOrderSink::submit` holds a
`common::shutdown::Critical` across each order unit, including a PostFill
`Exit`'s cancel-the-stop-then-close, but a `Critical` only matters to a drain,
and only the SIGTERM path (`common::server`) ran one. So a flip landing between
the cancel and the close exited with the stop cancelled and nothing closed.

## Fix

- `common::shutdown::stop(service)`: `begin()` then `drain()` within
  `drain_budget()` (moved here from `common::server`, which now calls it), with
  the same logging. `Drain::stop` is the instance form.
- `bot_runtime::active_watch::watch_then_stop`: `watch`, then `stop`. `main`
  calls it before `exit(0)`, so the flip takes the same drain as SIGTERM.
- Review follow-up: `driver::on_closed_bar` returns before anything else once
  `common::shutdown::is_stopping()` (counted in
  `bot_bars_skipped_stopping_total`), so a bar closing during the drain -- after
  SIGTERM or a flip -- starts no new order unit on the outgoing version.

## Evidence

- `services/bot-runtime/tests/version_flip_drain.rs` (its own binary, because
  it drives the process-wide drain): holds the critical section an Exit holds,
  flips the pointer, and asserts the watcher has NOT returned 1.5s later, then
  returns `Drained` once the section is released.
  Before (`watch_then_stop` = `watch` only, today's behaviour): FAILED, "the
  watcher returned -- and main exits -- while an Exit was between cancelling
  the stop and closing the position". After: passes.
- Same binary, `a_bar_that_closes_while_stopping_starts_no_new_order_unit`:
  with stopping set, a bar whose equity would trip the daily-loss kill makes no
  core-api call and submits nothing. Before the guard: FAILED with
  `[Exit { AAPL.US }, Halt { DailyLossKill }]` submitted.
- `common`: `stop_marks_stopping_and_waits_for_a_held_section`.
- `cargo test -p bot-runtime -p common` green; workspace clippy `-D warnings`
  (forced recheck of 20 crates) and `cargo fmt --check` clean.

Scope note: the drain waits for the unit in flight, as SIGTERM's does. A halt
already flattening several symbols when stopping begins takes one critical
section per symbol, so the drain can complete between two of them; the
untouched positions keep their broker-held protection. Same as SIGTERM.

## Live paper — still owed

Not run: other work shares the paper account in this phase. Recipe (crypto,
fills same-session):

1. Local core-api + a local bot-runtime in registry mode on a crypto spec with
   PostFill protection, holding a small position with its protective stop
   resting (make it with a manual order + stop, per memory, not a bot signal).
2. Delay the close: put a fault proxy between bot-runtime and core-api that
   holds `POST .../close` for ~10s and passes everything else through.
3. Trigger the bot's Exit, and during the held close flip the active version
   (`tools/promote` or the registry activate endpoint).
4. Expect in the bot log: the flip, then "in-flight critical sections
   drained", then exit; the close reaches core-api and the position is flat
   with no resting stop. Before the fix: exit within ~1s of the flip, the stop
   cancelled, the position still open.
5. Leave the account flat (0 positions, 0 open orders) and say so.
