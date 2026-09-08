# F-14 — account P&L provenance, verified

Date: 2026-09-08. Account: Alpaca **paper** (`PA34F0YHZ7B7`). No order was
placed, modified or cancelled; every broker call below is a `GET`.

## 1. Per-instrument realized P&L, against the real ledger

`account_pnl::fetch` run read-only against the **k3d trading database**
(port-forwarded; no writes, no migrations pending):

```
instruments=4 realized_total=-37.085320518955 costs=2 costs_total=-1.15
  SOXS.US    -36.060015
  BTC-USD.X   -0.725306518955
  AAPL.US     -0.24
  SOXL.US     -0.059999
  cost[1] Crypto fee (cash leg)    -0.54
  cost[2] Equity regulatory fee    -0.61
```

**Two recomputed by hand** from the raw `oms_orders` rows, to check the engine
rather than trust it:

| | fills | hand-computed | endpoint |
|---|---|---|---|
| `AAPL.US` | buy 307.30, 306.76, 306.97; sell 3 @306.97; buy 306.75; sell 1 @306.63 | −0.33 +0.21 +0 −0.12 = **−0.24** | −0.24 |
| `SOXL.US` | 4 round trips | +37.590003 −0.58 −135.970002 +98.90 = **−0.059999** | −0.059999 |

Both match to the last digit.

Worth recording: **every `AAPL.US` fill on this account is `origin = 3`** —
externally placed, kept by migration `0015` because it moved the account. The
strategy leaderboard drops those (no key to credit), so the per-instrument view
is the only surface that can show them. That is the concrete reason this had to
be a different fold and not a leaderboard filter.

## 2. Lifetime funding (`JNLC`) — the windowing decision, measured

The account's entire funding history is one row:

```json
{"id":"20260326000000000::a6b6982f-...","activity_type":"JNLC",
 "date":"2026-03-26","created_at":"2026-03-27T08:22:43.388507Z",
 "net_amount":"30000","status":"executed","currency":"USD"}
```

Captured with curl and used verbatim as the test fixture (goldens are captured,
never hand-written). My hand-computed `ts_ns` for it was **wrong**, and the test
caught it — recomputed as `1_774_599_763_388_507_000`.

The walk's `after` bound is **not** `deps.lookback`. Both bounds measured
against the live account:

| `after` | result |
|---|---|
| `2000-01-01T00:00:00Z` (the constant) | HTTP 200, the 30000 row |
| `now - 86400s` (`RECONCILE_LOOKBACK_SECS` default) | `[]` |

So a windowed walk reports lifetime funding as **zero forever**, and all-time
P&L against zero funding reads the entire balance as profit — here, $30,000 of
"profit" that is the deposit. There is deliberately no knob for this bound.

## 3. The live composition — vendor call → parser → insert

The stub test proves the wiring; this proves the seam it cannot. Real
`TradingClient` against `paper-api.alpaca.markets`, throwaway Postgres:

```
FIRST  FundingStats { seen: 1, inserted: 1, skipped: 0, errors: 0 }
SECOND FundingStats { seen: 1, inserted: 0, skipped: 1, errors: 0 }
NET_TOTAL              Some(30000)
FUNDING_TOTAL_ON_VIEW  Some("30000")
```

Second call is the idempotency proof: the walk re-reads from inception on every
sweep by design, so `ON CONFLICT DO NOTHING` is load-bearing, not tidy.

**A first run of this reported `NET_TOTAL 60000` and was wrong.** The throwaway
database still held the stub's `tick-test-jnlc` row (also 30000), left behind
because a deliberately-failed mutation run skips its own cleanup — the hazard
`leaderboard_db_it.rs` warns about, met in practice. Re-run on a clean database
gives 30000 and exactly one row. Recorded because the first number would
otherwise look like a double-count bug in the ingest.

## 4. Wiring, mutation-checked

`reconcile_tick_it.rs` now covers the funding pass. Both mutations were run and
both go red:

| Mutation | Result |
|---|---|
| delete `out.funding = ingest_funding(deps)` from `tick` | FAILED — "the funding ingest must have run" |
| bound the walk by `deps.lookback` instead | FAILED — asked `2026-09-07T14:48:02Z`, expected `2000-01-01T00:00:00Z` |

The second is the one worth having: it is the "simplification" a future reader
is most likely to make, and it fails silently in production.

## 5. Authenticated HTTP

Local core-api (`SUBMIT_ENABLED=true`, `RECONCILE_ENABLED` unset → disarmed),
seeded ledger, real session cookie:

```
GET /account/pnl -> 200
  by_instrument: BTC-USD.X 1234.5, SOXL.US 37.590003, AAPL.US -5.50
  realized_pnl_total 1266.590003
  costs: Crypto fee (cash leg) -0.54, Equity regulatory fee -0.61
  costs_total -1.15
  funding_total "30000"
  account_wide true
```

Unauthenticated the same route is **401**, so the router is mounted and the
guard is enforcing.

## 6. The panel, in a real browser

Real Chrome, cold full-page load, authenticated session, local core-api +
`dx build` server binary. The breakdown renders:

```
WHERE IT CAME FROM
  BTC-USD.X                       +$1,234.50
  SOXL.US                            +$37.59
  AAPL.US                             -$5.50
  Realized total                  +$1,266.59
  Crypto fee (cash leg)               -$0.54
  Equity regulatory fee               -$0.61
  All time (equity - funding)     +$2,287.01
  "Broker costs are account-level and are not allocated to a symbol..."
```

Equity read from the real broker was $32,287.01, so all-time is
`32287.01 - 30000 = 2287.01` — the arithmetic checks against the actual funding
row, in the browser, not just in a unit test.

**No hydration TypeError, and no `RequireAuth` error.** Every console error was
a WebSocket 404 — dx's hot-reload socket (absent when running the built binary)
and the market-data gateway (not running locally, hence "reconnecting…") — plus
one 500 from the chart-history fetch, which reads Timescale directly and has no
marketdata database in this setup. None of those are on this change's path.

### Two things this browser check found that no test could

**1. `services/web-ui/assets/tailwind.css` was committed STALE.** The first
render had every label and value jammed together with no spacing — including
`Equity`/`Since 1A`/`Today`, which this change never touched. Regenerating with
`npm run build:css` produced a different file (19,850 -> 20,863 bytes) and the
layout came out correct. Production is unaffected — `services/web-ui/Dockerfile`
line 30 runs `npm run build:css` — so this only ever bit a local run, but it bit
one hard enough to look like a layout bug in new markup.

**2. `dx serve` was not the way to run this.** It clobbers the client bundle:
the served HTML carried dx's hydration bootstrap but **no `<script src>` for the
wasm**, so nothing hydrated and the login form did a native GET submit with
credentials in the query string. `dx build --platform web` followed by running
the produced `server-*` binary directly serves a correctly wired bundle.

## The `EUCLEAN` build failure is btrfs after all

`dx build` failed repeatedly with `Failed to sync file after writing assets` /
`Structure needs cleaning (os error 117)`, which `docs/BACKLOG.md`'s F-13 entry
attributes to the SIZE of the linked debug binary and declares fixed by
`[profile.dev] split-debuginfo = "unpacked"`.

That explanation does not survive this session. The setting is present and
applying — 64,931 `.dwo` sidecars, and the binary is 108,864,632 bytes, the
post-fix size the entry itself quotes — and the build still failed. Measured
directly on the same filesystem, all of these SUCCEED: a 20MB write+fsync in
`target/dx`, a write+fsync in the exact output directory, an `fsync` on those
directories, and a full copy+fsync of the 108MB binary itself.

**Building with `CARGO_TARGET_DIR=/tmp/dxtarget` (tmpfs) succeeds, exit 0.**
Same source, same binary, same size — only the filesystem differs. So the fault
is the btrfs volume on `/home`, not the artifact's size, and the workaround is a
tmpfs target directory. The F-13 entry's "the disk is EXONERATED" is wrong; what
it correctly established is that a full scrub reports no errors, which is a
different claim.

Not chased further here: this is a workstation fault, not a repo defect.

## What is NOT proven here

- `ingest_funding` has run against the real vendor and inside the stubbed
  `tick`, but **not inside a live `tick` against the real broker** — the full
  tick also drives the protective sweep and the extended-hours expiry, which are
  mutating paths, and running those out-of-band against the paper account to
  test a read was not a trade worth making.

## Account state

No order was placed, modified or cancelled by this work; every broker call was a
`GET`, and the local core-api ran with `RECONCILE_ENABLED` and
`BROKER_STREAM_ENABLED` unset. The paper account is **not** flat — it holds one
`BTCUSD` position with a resting protective sell, filled 2026-09-08T08:07:08Z
under `capy-86b47386-…`. That is the k3d `btc-1h-mean-reversion` bot's own
position, placed through the platform's order path while this work was going on,
and it is broker-guarded. Deliberately left alone: flattening a running bot's
guarded position to satisfy a "leave the account flat" rule about positions this
work never created would be the more dangerous act.
