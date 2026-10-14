# `F-20`: a resting bracket's stop leg is not protection, on paper

**Date:** 2026-10-14, 09:46–09:55 ET, regular session.
**Host:** `capybara-paper` (devbox overlay), Alpaca **paper** account.
**Build:** core-api `ghcr.io/johnathonfox/capybara-core-api:dba74bd599574f909bd6dc8a896ee3131238a0aa`.
**Driver:** this session, through the `paper-run` job.
- [38574609021](https://github.com/johnathonfox/capybara-platform/actions/runs/38574609021)
  ran `f20` and `f20-controls`.
- [38575606308](https://github.com/johnathonfox/capybara-platform/actions/runs/38575606308)
  ran `f20-controls` again, after the fix to control B below.

Every order went through core-api's `POST /orders`,
`/positions/AAPL.US/cancel-orders` or `/positions/AAPL.US/close`, as the
service principal. This is PLAN's "F-20 paper": AAPL, 2 shares, account flat
first.

## The scenario (`f20`, run 38574609021)

| UTC | Step | Result |
|---|---|---|
| 13:46:25 | **Y:** bracket buy limit 2 at 310.96 (bid 345.51), take-profit 380.06, stop 293.68 | **202**; `new` |
| 13:46:27 | **X:** market buy 2 with `protective_stop_px` 328.23 | **202**; filled. Its post-fill stop `…-prot-0` was **placed** (`new`). |
| 13:46:37 | `cancel-orders` | **200**, 2 cancelled: X's stop, and Y with its legs. core-api: "protective stop cancelled; position re-armed for the sweep". |
| 13:46:39 | **Y again:** bracket buy limit 2 at 311.00, take-profit 380.11, stop 293.72 | **202**; `new`, both legs `held` |
| 13:46:4x | `GET /positions/protection?fresh=1` | AAPL.US qty 2, **`covered_qty` 0, `uncovered_qty` 2**, status `arming`. Reason: "a bracket entry is still filling: its stop leg is not active until the entry fills". Y's `held` stop (2 at 293.72) is listed under `stops`. |
| 13:46:47.095 | sweep | **WARN** "a bracket/OTO entry is still filling: its stop leg is dormant and does not protect the position, so this row re-arms what it can" (`position_qty` 2, `active_qty` 0, `dormant_qty` 2) |
| 13:46:47.397 | sweep | **"protective stop placed"**: `…-prot-1`, sell stop **2** at 328.23. Pass stats: `wanted: 3, placed: 1, not_settled: 2, failed: 0, broker_holds: 0`. |
| 13:46:47–13:47:01 | `GET /positions/protection?fresh=1` | **`covered_qty` 2** (not 4), `protected`. Both stops are listed: the new one at 328.23 and Y's `held` one at 293.72. |

- **Which branch of PLAN step 2:** `placed`, not the wash trade. Alpaca
  accepted X's sell stop beside Y's resting buy, so no wash-trade 403
  reproduced `F-20` on its own.
  - PLAN's "cancel X's stop from the blotter" became `cancel-orders`: core-api
    has no route that cancels one order. That route cleared X's stop and Y.
  - Y was placed again beside the now-stopless 2-share long, which is `F-20`'s
    exact state.
- **The sweep did not read Y's leg as cover.** Before `F-20` it would have
  read Y's `held` stop (2) as covering the 2-share long and decided
  `BrokerHolds`. Instead it logged the dormant-leg WARN and re-armed X's stop
  for the full 2.
- **The counter moved:** `protective_stop_dormant_leg_discounted_total{instrument_id="AAPL.US"}`
  went from 0 to 1 (core-api `/metrics`, before and after).
- **The protection view agrees.** It never counted the dormant leg. Its
  `covered_qty` went from 0 to 2 only once the re-armed stop rested, and
  never reached 4.
  - That view is what the Stop column renders (gap #1). This check read the
    route; it did not look at the screen in a browser.
  - The second read was marked `"stale": true`. That is the view saying a
    mutation overtook the pass it served (`protection_view::decide`); its
    contents already showed the re-armed stop.
- **`order_submissions`:** X, Y and Y-again each read `submitted`.
- Teardown cancelled the re-armed stop and Y (2), closed the long at market,
  and found the account flat.

## Controls (`f20-controls`)

| Run | UTC | Control | Result |
|---|---|---|---|
| 38574609021 | 13:47:04 | A: market OTO buy 1, stop 325.85 | **202**; filled 345.94; stop leg `new` |
| 38574609021 | 13:47:13 | B as first written: bracket buy **limit** 346.32 (ask 345.82 + 0.50) | **422** `marketable`: "plain buy limit 346.32 is immediately marketable vs touch 345.77/345.81"; `order_submissions` `rejected`; nothing reached the broker |
| 38574609021 | 13:49:06 | C: OTO buy limit 1 at 311.39, stop 294.09 | **202**; `new`, stop leg `held` |
| 38575606308 | 13:53:16 | A again: market OTO buy 1, stop 325.47 | **202**; filled 345.54; stop leg `new` |
| 38575606308 | 13:53:26 | **B: market bracket buy 1**, take-profit 365.63, stop 325.58 | **202**; filled 345.64; take-profit `new`, stop `held` |
| 38575606308 | 13:54:03 | sweep pass during B | `broker_holds: 2`, `placed: 0`, `failed: 0` |
| 38575606308 | 13:54:45 | C again: OTO buy limit 1 at 311.11, stop 293.83 | **202**; `new`, stop leg `held` |

**Control B as first written was the scenario's error, not core-api's.**
core-api refuses a limit already through the touch, as effectively a market
order, whatever its order class. Only a bracket's child legs bypass that check
(`risk/validate.rs` `marketability`). B now enters at market (commit 11784db),
and its rerun is the control PLAN asked for.

**The `broker_holds: 2` pass.** Once the bracket's parent filled, its `held`
stop counted as active protection. Two protection rows were open on AAPL.US:
control A's, whose own position had closed, and B's. Both were judged against
the one account-level position (CLAUDE.md principle 9), and the pass placed
nothing beside the bracket.

## The order frames (PLAN step 5)

Stored as golden fixtures:
`services/core-api/tests/fixtures/alpaca_orders_f20_{resting,oto_filled,bracket_filled,oto_resting}.json`,
provenance in `F20_ORDERS_PROVENANCE.md`, read by
`services/core-api/tests/f20_frames_golden.rs`. They settle the two open
questions:

- **An OTO is `order_class: "oto"`**, on the parent and on its leg.
- **Every group shares one `created_at` byte for byte**: the resting and
  filled bracket, and the resting and filled OTO, parent and legs alike.
  `coverage` pairs them with `unpaired_parents` 0 on all four frames.

What `plan::coverage` makes of each frame (flattened as the sweep's
`status=all` read carries them):

| Frame | Active | Dormant |
|---|---|---|
| Re-armed stop beside resting Y | 2 | 2 |
| The same, before the re-arm | 0 | 2 (all 2 shares armable) |
| Filled bracket | 1 | 0 |
| Filled OTO | 1 | 0 |
| Resting OTO | 0 | 1 |

Each test fails when its frame is edited. A parent's status flipped
filled↔resting, a leg's `created_at` moved by 1 µs, or a leg's class changed:
each turns its own test red.

## Seen along the way

- **Alpaca now stamps `group_id` and `group_role`** (`entry`, `take_profit`,
  `stop_loss`) on every member of an advanced order. The 2026-07-15 capture
  has neither, and core-api does not read them. They are a sturdier pairing
  key than `created_at`.
  - Run 1's late `status=all` read of control A's OTO, taken after its leg was
    cancelled, gave `created_at` to the microsecond (`…04.716662Z`). The read
    7 s earlier gave nanoseconds (`…04.716662397Z`).
  - Parent and leg agreed within each read, which is all the pairing needs.
- **`status=open` without `nested` omits `held` legs**, observed again. Run 1
  listed Y's parent and the re-armed stop, and neither held leg. This is why
  the sweep reads `status=all` (`alpaca::live_orders_query`).
- **The `marketable` message calls a bracket parent "plain"** ("plain buy
  limit 346.32"). In the code, "plain" means "not a stop-limit", but a
  bracket's limit is not plain. Cosmetic.

## Not provable on paper

Both are covered by the tests in PLAN's F-20 block:
- a true partial fill of the entry, which is what `pending_fill` and
  `armable_qty` are for;
- the by-id credit for a recorded stop older than the 500 orders read.

Account left flat: 0 positions, 0 open orders.
