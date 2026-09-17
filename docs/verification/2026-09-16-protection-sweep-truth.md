# Protection sweep checks recorded stops against the broker (#76, #79, #80)

**PASS, live paper, 2026-09-16 11:04–11:10 ET (regular session).** Alpaca
**paper** account `PA34F0YHZ7B7`, armed k3d stack, core-api
`capybara_core-api:prot-sweep-1789570988@sha256:45459b91…` (pinned by digest;
Running pod's `imageID` checked). Driven through the platform's own order path
as `capyop`; faults injected by cancelling orders directly at the broker.

## Fault → outcome

| Step | Evidence |
|---|---|
| Bracket entry | `AAPL.US` buy 1 market, TP 360.43, SL 317.05 → `202`, filled; legs `limit new` + `stop held` |
| Guarded | `ProtectStats { broker_holds: 1 }` |
| Fault 1: both legs cancelled **at the broker** | `204`, `204` |
| Re-armed (existing F-7 path) | 15:06:13Z `protective stop placed` `…-prot-0` stop 317.05, recorded |
| **Fault 2 (#76): the RECORDED stop cancelled at the broker** | `DELETE 8182082d…` → `204` |
| **Re-armed on a fresh key** | 15:07:16Z WARN `recorded protective order is no longer live at the broker; re-arming` (`dead_protective_order_id 8182082d…`), then `protective stop placed` `…-prot-1` |
| Close through the platform (takes the instrument lock) | `202`; `cancelling it before closing` → `protective stop cancelled; position re-armed for the sweep` → market sell `filled` |
| Next sweep | 15:08:20Z `retired … broker holds no position` |
| Two passes later | AAPL position `null`, **0 live AAPL orders** — no stray stop |

Before this change, Fault 2 was terminal: `all_wanted` filtered
`protective_order_id IS NULL`, only the Close handler ever cleared a recorded
id, and the row left the sweep's view permanently while the position sat naked.

## First pass on real data

The first sweep after deploy (10:54 ET, an intermediate build with the same
query change) examined three pre-existing rows the old query could not see and
retired all three: two SOXL rows (`broker holds no position`) and a SOXS row
from 2026-09-04 whose recorded stop had **filled** — retired with `its
protective stop filled` even though SOXS currently holds 35 shares from a newer
bot trade, which it therefore did not re-arm at the stale 46.36 stop.

## Not proven live, and why

- **The #79 race itself** (a close filling between the sweep's reads and its
  placement) is a sub-second interleaving that cannot be staged on demand. It
  is closed by construction — orders are read before the position, and Close
  and panic take the same per-instrument advisory lock the sweep takes — and
  covered by unit and Postgres tests. The live run shows the lock in the Close
  path does not break closing.
- **#80** (a row facing an opposite-side position) needs an exit and a reverse
  entry inside one sweep interval; unit-tested only.

## Account

AAPL flat, 0 AAPL orders. The account still holds `SOXS 35` with its bracket
legs (`limit new`, `stop held`) — the k3d SOXS bot's position, unrelated to this
run.
