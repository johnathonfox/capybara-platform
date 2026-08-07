# B5-BL9 — ledger true-up: correct `net_position` from the broker's own fee record

**Date:** 2026-08-06
**Status:** design, approved in outline; not yet planned or implemented
**Backlog entry:** `B5-BL9` (the `NOT STARTED — the ledger true-up` half)

## The problem, measured

`net_position` is not a stored field. It is derived, in exactly one file
(`services/core-api/src/submit/db.rs`), as a signed `SUM(filled_qty)` over
`oms_orders`. Both `db::net_position(id)` and `db::net_positions()` inline that
same sum; nothing else in the workspace computes it.

Alpaca charges its crypto taker fee **in kind on the buy**: the order reports
one `filled_qty`, and a smaller quantity actually becomes available. Measured
against the paper account on 2026-08-06 (activity history, not documentation):

| buy `filled_qty` | sell `filled_qty` | ratio |
|---|---|---|
| `0.0002` | `0.0001995` | 0.9975 |
| `0.000306621` | `0.000305854` | 0.9975 |
| `0.0005` | `0.00049875` | 0.9975 |

Exactly 0.25% every time. Both legs are recorded in `oms_orders` at their
broker-reported `filled_qty`, so a complete round trip leaves `+0.0000005`
behind. It never clears. It accrues.

Five consumers read that number, all through the two functions above:

| Consumer | Call site |
|---|---|
| Panic sweep enumeration | `admin/panic.rs:695` → `net_positions` |
| Flatten-all sweep | `admin/flatten.rs:155` → `net_positions` |
| Positions wire view (web-ui) | `submit/http.rs:200` → `net_positions` |
| Close sizing | `submit/http.rs:354` → `net_position` |
| Risk shortability gate | `submit/http.rs:580` → `net_position` |

A sixth reader, `leaderboard::fetch_fills`, does **not** go through them — it
reads `oms_orders` rows directly for FIFO attribution. It therefore needs
explicit handling; it will not be corrected for free.

## The key finding: the broker already tells us the answer

The backlog framed the hard part as classification — distinguishing "fee dust"
from "our ledger genuinely disagrees with the broker" — and proposed a derived
magnitude bound to separate them.

That framing is no longer necessary. Alpaca emits the correction as a
first-class record:

```json
{"id":"20260805000000000::d317e6f6-...","activity_type":"CFEE",
 "description":"Coin Pair Transaction Fee (Non USD)",
 "symbol":"BTCUSD","qty":"-0.0000005","price":"63994.48","net_amount":"0"}
```

`qty` **is** the dust: signed, in the instrument's own units, carrying the fill
price and a stable activity `id`.

This is strictly better than a tolerance gate, and it is better for the reason
the backlog itself cared about: **there is no threshold, so nothing can hide
under one.** Fee dust is identified by name, not by magnitude. Whatever
divergence remains *after* applying every CFEE row is, by construction, a
genuine ledger-vs-broker disagreement — and that is the loud case.

### Decisions taken

| Decision | Choice | Why |
|---|---|---|
| Where the correction lands | New `position_adjustments` table; `net_position` becomes `SUM(oms_orders) + SUM(adjustments)` | Keeps `oms_orders` a pure record of broker-reported fills. An adjustment is visibly not an order. |
| What FIFO does with it | Realizes it as a cost against whoever opened the lot | The fee is ~0.25% per side — not noise against strategy edge. Omitting it overstates crypto P&L systematically, and that feeds `W_PNL` on the leaderboard. |
| How dust is classified | By broker record (CFEE), not by magnitude | No tolerance gate; nothing can hide under a threshold. |
| Idempotency | `broker_activity_id` is the primary key | Re-ingestion is a no-op by construction, not by care. |

## Architecture

### 1. `position_adjustments` (migration `0012`)

```sql
CREATE TABLE position_adjustments (
    broker_activity_id TEXT PRIMARY KEY,
    instrument_id      TEXT      NOT NULL,
    qty_delta          NUMERIC   NOT NULL,
    price              NUMERIC   NOT NULL,
    kind               SMALLINT  NOT NULL,   -- 1 = CryptoFeeInKind
    ts_ns              BIGINT    NOT NULL,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX position_adjustments_instrument_idx
    ON position_adjustments (instrument_id);
```

`broker_activity_id` as the primary key is the whole idempotency story. Alpaca
activity ids are stable across pagination and re-reads, so an
`ON CONFLICT DO NOTHING` insert makes replay safe without a watermark being
*correct* — only efficient. This repo has been bitten repeatedly by
idempotency that depended on care rather than on a constraint.

`kind` is a discriminator from the start, so a future adjustment source (a
manual correction, a different venue's fee model) does not require a migration
to be distinguishable from crypto fee dust.

### 2. Ingestion — `reconcile::adjustments`

A new pass inside the existing reconcile loop (already env-gated by
`RECONCILE_ENABLED` and interval-driven, `reconcile/config.rs`):

1. `GET /v2/account/activities?activity_types=CFEE&page_size=100`, paginated by
   `page_token`, bounded by the configured lookback.
2. Keep rows that carry **both** a `symbol` and a non-zero `qty` — that is the
   in-kind ("Non USD") leg. Skip the cash leg (see *Out of scope*).
3. Resolve the **slashless** `symbol` (`BTCUSD`) to a canonical id
   (`BTC-USD.X`) through the registry. `reconcile/convert.rs` already does
   exactly this; reuse it rather than re-deriving the mapping.
4. Insert with `ON CONFLICT (broker_activity_id) DO NOTHING`.

An unresolvable symbol is logged and skipped, never guessed — a wrong
`instrument_id` on an adjustment would silently corrupt a different
instrument's position.

This writes `position_adjustments`, not `oms_orders`, so the "one interpreter"
rule (`reconcile/mod.rs`: reconcile never writes `oms_orders` directly) is
respected as stated.

### 3. `net_position` / `net_positions`

Both functions in `submit/db.rs` gain the adjustment sum:

```
net = SUM(oms_orders signed filled_qty)
    + COALESCE(SUM(position_adjustments.qty_delta), 0)
```

For `net_positions`, the `HAVING ... <> 0` filter applies to the **combined**
value, so an instrument whose only residual is fee dust drops out of the
enumeration entirely — which is precisely the panic-screen symptom that opened
B5-BL9.

Changing these two adjacent functions corrects all five consumers atomically.
No consumer keeps a stale number, because no consumer computes the sum itself.

### 4. FIFO attribution — `leaderboard::fetch_fills`

`fetch_fills` unions `position_adjustments` in as synthetic fills:

- new `FillSource::FeeInKind(String)` carrying the `broker_activity_id`
- `side = Sell`, `qty = abs(qty_delta)`
- **`price = 0`** — zero proceeds, so closing the dust realizes a loss equal to
  its cost basis. That is the fee, landing on whoever opened the lot.
- `sort_key()` returns `feeinkind:<activity_id>` for deterministic ordering
  within a `ts_ns`.

**`is_synthetic()` must return `false` for `FeeInKind`.** Its documented
contract is "moved no money and touched no broker", and a fee-in-kind fill did
both. `Handover` is the opposite case — a paper entry that moved nothing — and
conflating the two would silently exclude a real cost from anything that later
counts trades. This is called out explicitly because the enum's only existing
variant *is* the excluded kind, so the careless edit is the wrong one.

### 5. Residual-divergence detection — the loud case

After adjustments are applied, a reconcile pass compares `net_position(id)`
against broker `qty` from `GET /v2/positions` for every instrument that appears
in either source. Any non-zero residual is a genuine disagreement and is logged
at `warn` with both numbers and the instrument id.

No tolerance, no threshold, no suppression. If CFEE rows explain the whole
divergence the residual is zero on its own; if they do not, that is exactly the
thing worth being loud about.

An instrument present at the broker but absent from the ledger is reported the
same way. This is the case `admin/panic.rs:415` already documents as a gap that
live verification found once.

## Error handling

- An activities fetch failure aborts that pass and is logged; the next interval
  retries. No partial watermark is advanced on failure.
- An unresolvable symbol is skipped and logged; it never falls back to a guess.
- A residual divergence is reported, never auto-corrected. Correcting an
  unexplained divergence would be inventing a fill, which is the thing this
  design exists to avoid doing.
- `submit/db.rs`'s two functions keep their existing `Result<_, sqlx::Error>`
  signatures and error surfaces. The adjustment sum is folded into the same
  statement rather than issued as a second query, so there is no new partial
  state to reason about: either the caller gets a net that includes adjustments,
  or it gets the error it already handles today. A second query would introduce
  a failure mode where the order sum succeeds and the adjustment sum does not,
  and the tempting fallback — treat adjustments as zero — is precisely the
  silent wrong number this design exists to remove.

## Testing

- **Unit, pure:** CFEE row → adjustment mapping (in-kind leg kept, cash leg
  skipped, slashless symbol resolved, unresolvable symbol skipped).
- **Unit, pure:** FIFO with a `FeeInKind` fill realizes a cost equal to the
  dust's cost basis against the opening strategy; `is_synthetic()` is `false`.
- **DB integration (real Postgres):** `net_position` and `net_positions`
  reflect adjustments; an instrument whose entire residual is fee dust is
  excluded from `net_positions`; double-ingesting the same activity id inserts
  one row.
- **Mutation check** on the two `submit/db.rs` functions and the FIFO price
  choice — this repo has shipped tests that assert a bug as intent, and a
  `price = 0` that silently became `price = fill_px` would pass a naive test
  while erasing the whole point.
- **Live paper run — mandatory.** `net_position` feeds order sizing and FIFO
  reads the same rows; this is a money-path change. Recipe: `docker run`
  Postgres + `cargo run -p core-api` with `RECONCILE_ENABLED`, a small BTC
  round trip, then assert the ledger returns to exactly flat and the leaderboard
  shows the fee as a cost. Crypto, so market hours do not gate it. Leave the
  account flat and say so.

## Out of scope — filed, not dropped

The **cash-denominated CFEE leg** (`"Coin Pair Transaction Fee (USD)"`,
`net_amount: "-0.04"`) carries **no `symbol`**, and the equity `FEE` rows
(`TAF`, `CAT`, `REG`) are account-level too. They are real costs the leaderboard
also does not see, but they cannot be attributed to an instrument — let alone a
strategy — from the activity record alone. That needs its own attribution
design (match-by-time against fills is fragile and would be guessing).

**Action:** file as a new backlog entry rather than let it ride inside this one.
The B5-BL9 header exists because a live gap once sat inside an entry marked
`FIXED` and went uncounted.

## Also to fix in passing

`docs/BACKLOG.md` carries **two** `R-BL9` entries: line 183 marks it `FIXED`
(crypto protective stops, verified live 2026-08-04), while line 1036 still
reads as open, undone work. The stale one should point at the resolution. This
is the exact failure the file's own header warns about, and it already cost one
session's opening confusion.
