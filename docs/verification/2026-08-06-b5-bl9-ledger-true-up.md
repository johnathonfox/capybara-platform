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

## Fresh live trades — and the defect they found

Run on a full local rig: throwaway `postgres:16` (55432) + `redpanda` (9092) +
`cargo run -p core-api` with `SUBMIT_ENABLED`, `RECONCILE_ENABLED`,
`RECONCILE_INTERVAL_SECS=20`, `BIND_ADDR=127.0.0.1:8099`. **Not 8080** — k3d's
`serverlb` already holds it, and core-api exits with a bare
`Address already in use` that is easy to mistake for a code fault.

Real orders placed and filled through the whole path (`POST /orders` → risk →
Alpaca paper → reconcile → bus → `oms_orders`):

| Order | qty | avg fill |
|---|---|---|
| buy `capy-da8d002b…` | `0.0002` | `64355.17` |
| buy `capy-54cc52ba…` | `0.0002` | `64413.99` |
| close `capy-b20bb8d6…` | `0.0002` | — |

### The defect: an adjustment was applied whose fills the ledger never had

First fresh buy, immediately after reconcile ran:

```
oms_orders.filled_qty  0.0002
ledger net_qty         0.0001990   <-- wrong
broker qty             0.0001995
```

`ingest_adjustments` walks a lookback **window** over broker activities with no
requirement that the fills a fee corrects exist in our ledger. It had ingested
two `CFEE` rows dated **2026-08-05** — fees belonging to trades whose orders
were not in this database — and subtracted both from a position opened minutes
earlier. Silent over-correction of `0.0000005`.

This is **not** only a rig artifact. The first run of this feature against any
account with existing fee history reaches back over the same window and
mis-corrects exactly this way.

**Fix:** an adjustment counts only when its instrument has a fill at or before
the adjustment's posting time (`EXISTS` guard in both `submit/db.rs`
net-position queries and in `leaderboard::fetch_fills`). A fee always posts
after the fill it belongs to — measured at ~3h — so the guard never rejects a
legitimate correction. Regression test:
`an_adjustment_with_no_preceding_fill_is_not_applied`, confirmed RED before the
fix with `left: 0.0001995, right: 0.0002`.

**After the fix, same live state:**

```
oms_orders.filled_qty  0.0002
ledger net_qty         0.0002      <-- stale fees correctly NOT applied
```

Both stale CFEE rows remain *recorded* in `position_adjustments` — they are
broker facts and keep their ids reserved for idempotency — they are simply not
*applied*. Recording and applying are now separate decisions.

### What else the live run confirmed

- **The reconcile-loop wiring runs.** Previously untested by inspection only.
  Observed: `adjustment ingest complete AdjustmentStats { seen: 4, inserted: 2,
  skipped: 2, errors: 0 }`, then `inserted: 0, skipped: 4` on every subsequent
  pass — idempotency holding against the live broker across repeated sweeps.
- **`report_divergence` runs against the broker** and is accurate, naming both
  numbers: `ledger 0.0001990, broker 0.0001995`, later `ledger 0.0002, broker
  0.000399`. The safety net caught the defect above rather than hiding it.
- **The risk gate refused a sell** that the (truncated) ledger read as opening a
  short: `not_shortable: sell of 0.0001995 takes net 0 short`. Correct.
- **A complete ledger round trip nets to zero** and drops out of enumeration:
  buy `0.0002`, sell `0.0002`, `GET /positions/ledger` → `[]`.
- `client_order_id` must be `capy-` **followed by a UUID** — a `capy-` prefix
  alone is rejected.

### Still not observed

The fee for these fresh trades had not posted when the run ended — a `CFEE`
lags its fill by roughly three hours. So *this* trade's own dust clearing to
exactly zero remains unobserved; what is proven is that 81 real historical CFEE
rows parse, resolve, insert, are idempotent, and now apply only where their
fills exist.

## NOT proven — read this before treating B5-BL9 as fully closed

- **A fresh trade's own fee clearing to zero was not observed.** A `CFEE` lags
  its fill by ~3h, so the final step — this trade's dust cancelling exactly — is
  inferred from the 81 historical rows, not watched. Re-checking the rig after
  the next daily fee batch would close it.
- ~~**`sweep.rs::run` still has no automated test.**~~ **CLOSED.** The loop body
  is now `sweep::tick`, driven by `tests/reconcile_tick_it.rs` against a stub
  Alpaca (local axum) plus a real Postgres. All four passes assert observable
  work, and **each was mutation-confirmed**: deleting the reconcile, protective,
  ingest or divergence call turns the test red.

  The first draft of that test was itself unfalsifiable — it asserted
  `protect.wanted == 0`, which is also what `ProtectStats::default()` returns
  when the call is deleted. It now seeds an entry that makes `wanted == 1`. A
  wiring test whose assertion survives deleting the wiring is the same defect
  class it exists to catch, so it is worth stating that it was caught here by
  mutation and not by inspection.
- **The reconcile re-emit path did not replay a terminal order** after the
  ledger was truncated (`orders_seen: 1, updates_emitted: 0`), so a wiped
  `oms_orders` cannot rebuild itself from broker history alone. Pre-existing
  behaviour, unrelated to this change, but worth knowing before anyone treats
  reconcile as a ledger-rebuild tool.

## Account state

**Flat at the end — 0 positions, 0 open orders**, confirmed against
`GET /v2/positions` and `GET /v2/orders?status=open`.

Three orders were placed and filled during this run (two buys, one close). A
residual `0.000199 BTC` was left over because a mid-run `TRUNCATE` from the test
suite destroyed the ledger rows for the first buy, after which the risk gate
correctly refused to sell against a zero ledger. That residue was flattened
directly at the broker (`DELETE /v2/positions/BTCUSD`) as operator cleanup for a
rig artifact. Nothing was left open.
