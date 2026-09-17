# Protection sweep reads the broker once per instrument (#125) — verified 2026-09-16

## What changed
- **Grouped by instrument.** The sweep (`protect::sweep_unprotected`) takes one
  instrument at a time. It holds the per-instrument lock (#79) across the whole
  group and reads the symbol's orders, then the position, once.
- **Re-reads after changes.** It reads again after anything the pass changes: a
  placement or its attempt, a cancel, a cleared dead stop, or a retirement.
  Nothing is acted on from a read older than the last change.
- **Busy instruments cost nothing.** A busy instrument is skipped whole with no
  broker call. A failed read fails that group's rows without re-asking once per
  row.
- **Paged by instrument, least recently swept first.** This uses a new
  `order_submissions.protection_swept_at` column (migration 0019).
  - An instrument with a never-swept row leads, so a new entry is reached on
    the next pass.
  - Every instrument is reached within `ceil(instruments / 100)` passes.
  - Rows used to be paged oldest first, 100 at a time. A long-lived instrument
    that kept adding entries could keep a new unprotected entry on another
    instrument off the page indefinitely.
  - A group loads that instrument's rows whole, so `superseded` now always sees
    the newest filled entry. Before, it only saw what fit on the row page. The
    backstop cap is 500 rows per instrument; it keeps the newest and logs when
    hit.
- **Fill trigger unchanged.** It still does one position read and places for
  its one entry. Both paths share one `place_and_record`.

## Invariants and how each is held
| Invariant | Held by |
|---|---|
| Orders read before the position, under the instrument lock | `read_broker` does orders then position; lock taken before the first read. `a_placement_forces_a_re_read_before_the_next_row_acts` pins the order. |
| Lock held across the group | `the_instrument_lock_is_held_across_the_whole_group`: a Close queued mid-group gets the lock only after the group's last broker call, and no row is skipped as busy. **Fails on main** (1 of 3 rows examined). |
| One read of each kind when nothing changes | `rows_on_one_instrument_cost_one_read_of_each_kind_when_nothing_changes`. **Fails on main** (3 reads). |
| Never act on a stale read | The two re-read tests, plus proptest `no_mutation_acts_on_a_read_older_than_the_last_change` (random sides × no/live/dead recorded stops × long/short; the stub logs ledger retirements into the call order). With the invalidation removed, both re-read tests and the property fail. The property's shrunk case is saved in `protect_sweep_it.proptest-regressions`. |
| A new unprotected entry is reached | `a_new_unprotected_entry_is_reached_behind_a_long_lived_instrument` (100 BTC rows + 1 new ETH row). **Fails on main.** `instruments_left_off_a_pass_lead_the_next_one` checks the rotation. |
| Busy instrument costs no call | `a_busy_instrument_is_skipped_without_a_broker_call` |
| `?status=open` hides a held leg; 404 vs fully reserved; GTC; `min(ledger, qty_available)` | Unchanged code paths (`list_live_orders_for_symbol`, `position_snapshot`, `protective_qty`, `to_alpaca_body`), now called from `read_broker` and `place_and_record`. |

Gates: `cargo fmt --all --check` and `cargo clippy --workspace --all-targets
-- -D warnings` are clean, and `cargo test --workspace` passes. Every core-api
`#[ignore]` Postgres test passes against a throwaway postgres:16, including
the 8 new ones in `tests/protect_sweep_it.rs` and all 16 in `submit_db_it`.

## Live paper run
Both runs used the same setup:
- **core-api:** a local build, `RECONCILE_ENABLED=true` with a 25s interval.
- **Database:** a fresh throwaway Postgres.
- **Kafka:** a throwaway Redpanda, never k3d's.
- **Broker:** Alpaca PAPER behind a logging forward proxy that records every
  trading-API call; credentials are forwarded, never logged.

The account was flat before the run (01:48 UTC).

The broker position was one real market buy of 0.0004 BTC, which fee-shaved
to `BTCUSD 0.000399` with no stop. Ledger:
- **`-a`:** buy, filled, no stop recorded. Superseded by `-b`, so it must not
  arm.
- **`-b`:** buy, filled, no stop recorded. Arms: exactly one stop.
- **`-c`:** sell, filled. Its trade is over because the broker is long, so it
  retires.

Broker calls per sweep pass, excluding the reconcile work around it:

| pass | `main` @ e2580f2 | this branch |
|---|---|---|
| 1 | orders, position, orders, position, **POST stop**, orders, position | orders, position, **POST stop**, orders, position |
| 2 | orders, position, orders, position | orders, position |
| 3 | orders, position, orders, position | orders, position |

Both runs reached the same result:
- **Stop placed:** one `sell stop_limit 0.000399 @ 60000 / 59700 GTC` on `-b`'s
  key (branch: `6f7265d3…`, status `new` at the broker).
- **Other rows:** `-a` not armed and `-c` retired. Passes 2–3 report
  `broker_holds: 2` with no placement, so an already-protected instrument
  places nothing.
- **Branch metrics:** `protective_stop_sweep_broker_reads_total 4` (2 + 1 + 1),
  `protective_stops_placed_total 1`.
- **Rotation:** all three branch rows have `protection_swept_at` set.

The two binaries were told apart by `strings | grep
protective_stop_sweep_broker_reads_total`: 0 hits in main, 2 in the branch.

Alpaca keeps a cancelled order's `client_order_id` reserved, so each run
seeded its own id prefix (`main125-*`, `branch125-*`).

Cleanup:
1. Cancelled main's stop and the branch's stop.
2. Sold 0.000399 BTC at market (filled).
3. **Account after (01:55:49 UTC): 0 positions, 0 open orders.**
