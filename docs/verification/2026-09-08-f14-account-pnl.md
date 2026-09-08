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

## What is NOT proven here

- `ingest_funding` has run against the real vendor and inside the stubbed
  `tick`, but **not inside a live `tick` against the real broker** — the full
  tick also drives the protective sweep and the extended-hours expiry, which are
  mutating paths, and running those out-of-band against the paper account to
  test a read was not a trade worth making.
