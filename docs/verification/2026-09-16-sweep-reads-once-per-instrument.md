# Protection sweep reads the broker once per instrument (#125) — verified 2026-09-16

## What changed
- **Grouped by instrument, in read epochs.** The sweep
  (`protect::sweep_unprotected`) takes one instrument at a time.
  - An **epoch** takes the per-instrument lock (#79), reads the symbol's
    orders and then the position once, and decides rows from that read while
    nothing has changed.
  - The epoch ends, releasing the lock, when a row mutates anything (a
    placement or its attempt, a cancel, a cleared dead stop, a retirement), once
    that mutation is done. It also ends when `SWEEP_LOCK_EPOCH_MS` (default
    500ms, counted from the end of the read) is spent.
  - The next row that needs the broker starts a new epoch: it yields 100ms (two
    of `lock_instrument`'s poll intervals), takes the lock and reads again.
- **Why epochs, not one hold for the whole group.** The first version held the
  lock for the whole group (#161 review, CRITICAL).
  - Panic and flatten-all wait 3s for the lock, then act unlocked by design.
  - A long group on a busy instrument could outlast that wait, bringing back
    the #79 race. It also kept a pool connection idle in a transaction.
  - A hold is now at most one read pair, the budget, and the one row that
    decided to act: about 2s at default pacing. Pacer contention or a hung
    call can stretch any paced call, as it could with the per-row lock before
    #125.
- **Busy instruments cost nothing.** If an epoch finds the instrument locked,
  the rest of the group is skipped with no broker call. A failed read fails the
  remaining rows without re-asking the broker once per row.
- **Paged by instrument, least recently swept first.** This uses a new nullable
  `order_submissions.protection_swept_at` column (migration 0019).
  - An instrument with a never-swept row goes first.
  - Every instrument is reached within `ceil(instruments / 100)` passes.
- **Per-instrument window, rotating.** At most 500 rows per instrument per pass.
  - The window rotates least-recently-swept first, so an instrument that stays
    above 500 has every row reached within `ceil(rows / free slots)` passes.
  - Each side's newest filled row is always in the window, so `superseded`
    decides every row exactly as it would over the full set.
  - Deferred rows log a warning naming the instrument and count, and are
    counted in `protective_stop_sweep_rows_deferred_total{instrument_id}`.
- **Only decided rows advance the rotation (#161 re-review HIGH).**
  `protection_swept_at` is stamped only on rows a read epoch actually decided.
  - A settled row counts when its outcome was not a failure. An unsettled row
    counts whenever it was reached, since it needs no broker read.
  - A busy lock, a failed lock or read, an `instrument_ctx` failure, or an
    epoch that ends mid-group leaves the unreached rows with their old stamp.
  - Instruments are ordered by their least recently swept row (`min`, not
    `max`). So a contended or failing instrument stays at the front instead of
    being pushed to the back every pass, which was starvation by contention.
  - This touches no broker call and doesn't change the order of broker calls,
    so the live runs below still hold.
- **Fill trigger unchanged.** Both paths share one `place_and_record`.

## Invariants and how each is held
| Invariant | Held by (all in `tests/protect_sweep_it.rs`) |
|---|---|
| A 3s emergency waiter gets the lock during a long group, and never acts unlocked | `a_bounded_emergency_waiter_gets_the_lock_during_a_long_slow_group`: 30 rows × 250ms by-id lookups, a `lock_instrument(3s)` contender. **Fails with the group-wide lock**, and fails if the yield between epochs is removed. |
| Every sweep broker call is made under the lock | `no_sweep_broker_call_starts_while_a_contender_holds_the_lock`: the stub flags any call that starts while a contender holds the lock. Zero flagged. |
| One read pair when nothing changes, even on a slow broker | `rows_on_one_instrument_cost_one_read_of_each_kind_when_nothing_changes`, `a_slow_read_does_not_spend_the_epoch_budget`. The second **fails if the budget runs from the lock** (3 reads) — the defect the live re-run caught. |
| Orders before position; re-read after a placement or retirement | `a_placement_forces_a_re_read_before_the_next_row_acts`, `a_retirement_forces_a_re_read_before_a_later_placement` |
| Never act on a stale read | proptest `no_mutation_acts_on_a_read_older_than_the_last_change` (random sides, recorded stops none/live/dead, long or short; ledger retirements logged into the call order); shrunk case committed. Fails with the re-read removed. |
| A new entry is reached; instruments rotate | `a_new_unprotected_entry_is_reached_behind_a_long_lived_instrument`, `instruments_left_off_a_pass_lead_the_next_one` |
| The 500-row window rotates and never changes a decision | `the_per_instrument_window_rotates_without_changing_superseded` (cap 4, 8 rows, both sides). Fails with the anchor removed (a decision changes), and fails with a fixed newest tail (rows never reached). |
| Busy instrument costs no call | `a_busy_instrument_is_skipped_without_a_broker_call` |
| An unexamined instrument keeps its stamp and leads | `a_busy_instrument_keeps_its_stamp_and_leads_the_next_page`, `a_failed_read_keeps_the_stamp_and_leads_the_next_page`, `only_rows_a_read_epoch_decided_are_stamped` (after a full pass, a contended pass re-stamps exactly the decided prefix). All three **fail when every row is stamped unconditionally**, and the last also fails with `max` ordering. |

Gates: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets
-- -D warnings` are clean, and `cargo test --workspace` passes. Every core-api
`#[ignore]` Postgres test passes against a throwaway postgres:16 (21 files,
including the 11 above).

## Index for `sweep_page` (review MEDIUM): measured, not added
Test data: 300k submissions over 60 instruments, 20k still wanting protection
(2,500 on the busiest), `VACUUM ANALYZE`, median of 7 `EXPLAIN ANALYZE` runs.

| query | existing indexes | + `(instrument_id, ts_submitted, client_order_id) INCLUDE (protection_swept_at)` partial |
|---|---|---|
| instrument discovery | 16.8 ms, 4,250 buffers | 15.7 ms, 3,874 buffers |
| per-instrument window (2 instruments) | 8.2 ms, 10,595 buffers | 12.2 ms, 10,470 buffers |

- **Discovery:** the existing partial index `order_submissions_wants_protection_idx`
  already narrows it to wanting rows. The cost is the join to `oms_orders`, a
  parallel seq scan the new index does not change.
- **Window:** the new index turns the instrument filter into an index condition,
  but the 2,500 `oms_orders` primary-key probes dominate.

At about 25ms per pass on this ledger, the extra write cost on every submission
isn't justified.

## Live paper runs
Common setup:
- **core-api:** a local build of this head.
- **Database:** a throwaway Postgres.
- **Kafka:** a throwaway Redpanda, never k3d's.
- **Broker:** Alpaca PAPER behind a logging proxy; credentials are forwarded,
  never logged.

The account was flat before (02:33 UTC).

### A. The recipe (same ledger as the first run)
- **Position:** one real buy of 0.0004 BTC (0.000399 after the fee), no stop.
- **Ledger:** `-a` an older buy that must not arm, `-b` the newest buy that
  arms, `-c` a sell whose trade is over, which retires.

Broker calls per pass:

| pass | `main` @ e2580f2 (earlier run) | first head (budget counted from the lock) | this head |
|---|---|---|---|
| 1 | 3 read pairs + POST | 2 read pairs + POST | 2 read pairs + POST |
| 2 | 2 read pairs | **2** read pairs | 1 read pair |
| 3 | 2 read pairs | **2** read pairs | 1 read pair |

- **The middle column is a defect.** On paper the paced read pair takes about
  1s. A budget that included it spent itself (`epoch_budget_spent_total 2`) and
  re-read after one row, which cancelled the saving.
- **The fix:** start the budget after the read, with a 500ms default.
  `a_slow_read_does_not_spend_the_epoch_budget` pins it.
- **This head:** one `sell stop_limit 0.000399` on `-b`'s key, placed before the
  re-read. `-a` was not armed and `-c` retired. Passes 2–3 reported
  `broker_holds: 2`. `protective_stop_sweep_broker_reads_total 4`, and no epoch
  spent its budget.

### B. flatten-all against a group in flight
Setup:
- The same real position.
- A ledger of 14 older filled buys, each recorded against a protective order id
  the broker has never seen, so each row costs one paced by-id lookup (404) and
  none arms, plus the newest buy.
- core-api with `AUTH_ENABLED=true`, a throwaway service token and
  `SUBMIT_ENABLED=true`.
- A driver fired `POST /admin/positions/flatten-all` as soon as the proxy logged
  the sweep's second by-id lookup. flatten-all takes the same bounded
  `emergency_instrument_lock` (3s, then unlocked) as panic.

Sequence (proxy + core-api logs):
- `19:39:15` sweep: orders, position (epoch 1)
- `19:39:16.18 / 16.49` by-id lookups for `old01`, `old02`; the epoch budget is spent
- `19:39:16.59` sweep yields, then finds the lock HELD: `instrument busy …; retrying next pass (rows_left 13)` — the sweep made no broker call from here to the end of this pass
- `19:39:16` flatten-all under the lock: position read, then `POST` market sell 0.000399 (`c4aee835…`), filled at 76344.10
- flatten-all answered 200 in 2.10s. **`emergency sweep proceeding without the instrument lock` did not appear** (0 matches).
- `19:39:39` next pass: the broker holds no position, and all 15 rows retire.
  Each retirement ends its epoch, so this pass took 15 read pairs. That is the
  same call count as main's per-row reads, and it happens once in these rows'
  lifetime.

Cleanup:
1. Cancelled the recipe run's stops.
2. flatten-all closed the position.
3. **Account after (02:40:25 UTC): 0 positions, 0 open orders.** All `g125-*`
   containers removed.

## First run (before the epoch redesign)
- `main` took 3/2/2 read pairs per pass; the group-lock head took 2/1/1. Both
  placed the same single stop and made the same retirement.
- Account flat at 01:55:49 UTC.
- The group-wide lock that run used is the one the review blocked; it's
  replaced above.
