# B5-BL9 — ledger true-up: verification record

**Date:** 2026-08-06
**Account:** Alpaca **paper** (`.env` credentials, not the MCP connector account)
**Spec:** `docs/superpowers/specs/2026-08-06-b5-bl9-ledger-true-up-design.md`
**Plan:** `docs/superpowers/plans/2026-08-06-b5-bl9-ledger-true-up.md`

## What was measured, not assumed

The backlog described the fee shave but the *mechanism* was never measured. It
is now, from the paper account's own activity history:

| buy `filled_qty` | sell `filled_qty` | ratio |
|---|---|---|
| `0.0002` | `0.0001995` | 0.9975 |
| `0.000306621` | `0.000305854` | 0.9975 |
| `0.0005` | `0.00049875` | 0.9975 |

Exactly **0.25% shaved in kind on the buy**, every time. Both legs are recorded
in `oms_orders` at their broker-reported `filled_qty`, so every complete round
trip leaves `+0.0000005` of permanent dust in `net_position`.

**The finding that changed the design.** Alpaca does not merely cause the
divergence, it *reports* it — as a first-class `CFEE` activity:

```json
{"id":"20260805000000000::d317e6f6","activity_type":"CFEE",
 "description":"Coin Pair Transaction Fee (Non USD)",
 "symbol":"BTCUSD","qty":"-0.0000005","price":"63994.48","net_amount":"0"}
```

That `qty` **is** the dust — signed, in the instrument's own units, with a
stable id. So the backlog's stated hard part ("the hard part is not the write,
it is the classification") largely dissolves, and the derived magnitude bound it
proposed was **not** implemented: fee dust is identified by name, so there is no
threshold for a real divergence to hide under. That was the entry's own stated
worry.

Two wrinkles the raw payloads surfaced, neither of which was in the spec before
measuring:

1. Alpaca emits a **second** `CFEE` per round trip — `"(USD)"`, carrying
   `net_amount: "-0.04"` and **no `symbol`**. It is the cash fee on the sell. It
   is a real cost, but not attributable to an instrument from the record alone,
   so it is skipped and filed separately rather than guessed at.
2. **A `CFEE` posts hours after the fill it references** — fill `01:05:53Z`, fee
   `04:21:30Z`. This turned out to be load bearing in our favour: ordering
   adjustments by posting time guarantees the opening buy is already a FIFO lot
   when the correction consumes it, so the correction can never open a phantom
   short at price zero.

## Live run — what was exercised against the broker

`live_paper_cfee_history_ingests_and_is_idempotent` in
`services/core-api/tests/adjustments_db_it.rs`, run against the paper account
with a real Postgres. Read-only at the broker: it places nothing and cancels
nothing.

```
live CFEE: 81 rows, 47 kept, 34 skipped (cash leg), 47 inserted
test result: ok. 6 passed; 0 failed
```

| Property | Result |
|---|---|
| Real CFEE payloads parse | **81/81**, no failures — the test panics on any parse error rather than skipping |
| In-kind leg identified | **47 kept**, every one resolving to a canonical `.X` crypto id via the registry |
| Cash leg identified and skipped | **34 skipped** — the test asserts both legs are present, so a change that silently stopped seeing one would fail |
| Slashless symbol resolution | `BTCUSD` → `BTC-USD.X` on real payloads |
| Idempotency | second pass over identical payloads inserted **0** rows |

Idempotency is the property the `broker_activity_id` primary key exists to
guarantee, and it is proven here against **real** Alpaca activity ids rather
than a fabricated one.

## Offline gates

- `cargo test --workspace` — **1568 passed, 0 failed**, 77 ignored
- `cargo clippy --workspace --all-targets -- -D warnings` — clean
- `cargo fmt --all --check` — clean (**run bare**, never piped: a pipe reports
  `tail`'s exit code and once let a fmt-dirty commit reach main)
- `just contracts` — ok

**Mutation checks — all three confirmed to fail the suite**, because a green
suite proves nothing about a test that cannot go red:

| Mutation | Test that reddened |
|---|---|
| Delete the adjustment term from `net_position` | `a_fee_shaved_round_trip_nets_to_exactly_zero` |
| Revert `net_positions` to the orders-only sum | `a_dust_only_instrument_drops_out_of_the_enumeration`, `a_real_position_still_enumerates_despite_an_adjustment` |
| Price the FIFO correction at the CFEE fill price instead of zero | `an_in_kind_fee_is_attributed_as_a_cost_to_the_opening_strategy` (`left: 64000, right: 0`) |

## Two real defects found by this work

1. **The defect itself, reproduced in code before it was fixed.** With both legs
   of a fee-shaved round trip seeded, `net_positions()` returned
   `[("BTC-USD.X", 0.0000005)]` — a flat book enumerating as a live position,
   which is exactly the panic-screen symptom that opened B5-BL9.
2. **A cross-test-file leak this change created.** `fetch_fills` reads
   `position_adjustments` globally, while `leaderboard_db_it.rs` deliberately
   does not truncate (it isolates by unique strategy id). A row left behind by
   `adjustments_db_it.rs` entered that file's FIFO lot book and turned an
   expected `70` into `69.9999850` — precisely `0.0000005 × 30`. Truncating only
   on the way *in* protected one file and nothing else. Fixed by clearing on the
   way out too, and by adding `position_adjustments` to three other harnesses'
   truncate lists.

A hand-computed nanosecond constant was also wrong and had propagated into two
files before `rfc3339_round_trips_a_real_vendor_timestamp` caught it.

## NOT proven — read this before treating B5-BL9 as fully closed

- **No fresh trade was placed.** The run ingests the account's *existing* fee
  history. The full loop — trade now, fee posts hours later, ledger goes exactly
  flat — was not observed end to end, because the fee takes hours to post. What
  is proven is that real CFEE payloads parse, resolve, insert, and are
  idempotent; what is inferred is that a *new* one will behave like the 81
  already examined.
- **The reconcile-loop wiring was not exercised in a running process.**
  `ingest_adjustments` and `report_divergence` are called from `sweep.rs::run`,
  and that call site has no test. The functions they call are tested; the
  wiring is by inspection only. This is the same shape of gap that hid defects
  before — service wiring is exactly where "looks fine, does nothing" lives.
- **`report_divergence` has never run against the broker.** Its pure comparison
  is unit-tested over the union of both sides; the broker-reading wrapper is not.

## Account state

The account was **flat before and after** — 0 positions, 0 open orders. The live
test is read-only at the broker; nothing was placed, filled or cancelled.
