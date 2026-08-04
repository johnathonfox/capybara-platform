# R-BL5 slice 4 — live verification of handover accounting

**Date:** 2026-08-04
**Branch:** `r-bl5-slice4-handover`
**Account:** Alpaca **paper**, left flat — 0 positions, 0 open orders, confirmed
at the broker after the run. No order was placed by this slice; the fills below
are seeded rows in a throwaway database.

Rig: throwaway `postgres:16` on 55432 + `cargo run -p core-api`
(`AUTH_ENABLED=true`). No Redpanda — see §5.

---

## 1. The trap: restart is not handover

Reporting the SAME version repeatedly is what every restart, pod eviction and
ordinary deploy looks like. Proven FIRST, deliberately, so a handover row
appearing afterwards is unambiguous evidence of the flip rather than of a
restart.

```
POST /strategies/rbl5-live/running-version {"version":2,...}  -> {"handovers_recorded":0}
POST (same body again)                                        -> {"handovers_recorded":0}
POST (same body again)                                        -> {"handovers_recorded":0}

SELECT count(*) FROM strategy_handovers WHERE from_id='rbl5-live';  ->  0
```

Had this re-based on each restart, the old version's attributed P&L would
inflate without bound — and nothing about the resulting number would look wrong.

## 2. A real version flip

```
POST .../running-version {"version":3,"ts_ns":2000,
                          "marks":[{"instrument_id":"BTC-USD.X","qty":"0.5","mark_px":"65000"}]}
   -> {"handovers_recorded":1}

 from_version | to_version | qty | mark_px | ts_ns
            2 |          3 | 0.5 |   65000 |  2000
```

## 3. Idempotence, and money on the wire

```
POST the IDENTICAL flip report again  -> {"handovers_recorded":0}   (rows still 1)
POST with qty as a JSON number 0.5    -> 422
```

The retry is a no-op, which is what makes the bot's retry-until-success loop
safe. A JSON number for money is refused rather than coerced through a float.

## 4. The handover splits a total; it never changes it

Seeded: `v2` opens 0.5 @ 60000 (ts 1000); an untagged close sells 0.5 @ 70000
(ts 3000). A handover `v2 → v3` at 65000 sits between them (ts 2000).

```
GET /leaderboard  WITHOUT the handover ->  realized_pnl = 5000.0
GET /leaderboard  WITH    the handover ->  realized_pnl = 5000.0
```

The split it creates: v2 books `0.5 * (65000-60000) = 2500`, v3 books
`0.5 * (70000-65000) = 2500`. The operator-visible row does not move because a
version flipped — which is the property that keeps the leaderboard trustworthy
across a deploy.

## 5. NOT proven

- **A bot-emitted handover.** No Redpanda in this rig, so no bar reached
  `driver::on_closed_bar` and `FirstBarReport` never fired against a live
  core-api. The endpoint it would call is proven above, and the reporter's own
  behaviour (fires once, on the first bar, at that bar's close; retries on
  failure; reports a flat strategy with no marks) is covered by unit tests —
  but the two have not been exercised end to end.
- **A handover with a real broker position.** The marks above are seeded values,
  not a position bot-runtime actually held.
- **Per-version P&L on any screen.** Nothing exposes it, so the design's
  "must be labelled *attributed*, not cash" display constraint is **not yet
  triggered**. It becomes a hard gate for whoever first surfaces a per-version
  figure: no money moves at the mark, the number will not tie to the broker's
  realized P&L, and an unlabelled figure would be the next B4-BL6.

## 6. Mutation check

Passing tests do not prove working tests, so each behaviour was deliberately
broken:

| Mutation | Result |
|---|---|
| `handover_needed` fires on every restart (the trap, inverted) | CAUGHT by the unit test **and** the DB test |
| zero-qty positions still emit a handover row | CAUGHT |
| `fetch_fills` swaps the close/open sides | **SURVIVED** every fifo unit test; CAUGHT only by the DB replay test |

The third is why `fetch_fills_replays_a_handover_row_into_a_correctly_sided_synthetic_pair`
exists. The fifo tests build the synthetic pair inside their own module, so they
prove the ENGINE handles a correct pair — they cannot catch `fetch_fills`
building a wrong one, and swapping those sides silently inverts who earned what.
Same gap shape as the version-key hole found earlier the same day.
