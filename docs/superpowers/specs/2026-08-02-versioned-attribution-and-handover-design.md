# Versioned Attribution + Strategy Handover — Design

**Status:** design, pending review
**Date:** 2026-08-02
**Scope class:** order-path write (one additive request field + one additive column) plus a read-time computation change. Money-path.
**Depends on:** `2026-07-27-live-pnl-fifo-attribution-design.md` (shipped). **Feeds:** `R-BL5` (the registry→execution bridge).

## What already exists — read this before assuming a gap

Per-order strategy attribution **is built and running**. A previous draft of
R-BL5 claimed it was not; that was wrong and is corrected there.

- `order_submissions.strategy_id` (nullable `text`) is written by
  `submit::db::write_ahead` from `OrderRequest.strategy_id`.
- `bot-runtime`'s `sink.rs` tags the submit body with its own `strategy_id`
  when non-empty.
- `leaderboard::fetch_metrics` LEFT JOINs `order_submissions` onto
  `oms_orders` on `order_id = client_order_id` and builds `fifo::Fill`s.
- `fifo::realized_pnl_by_strategy` replays them into realized P&L per
  strategy, attributed to **whoever opened the lot**.
- That number carries `W_PNL = 0.2` of the composite score.

So this design is not "add attribution". It is two narrower things.

## Problem 1 — attribution has no version

The key is `strategy_id` alone. R-BL5's active pointer is `(id, version)`, and
the handover it introduces is normally **between two versions of the same
strategy** — `btc-reversion v2` → `v3`. Those are one bucket today, so the
split a handover exists to make is not expressible.

## Problem 2 — the handover rule contradicts FIFO's core principle

The decided rule (operator, 2026-08-02) is **transfer at fair value**: on
handover the position marks to market, the old version books its P&L up to
that mark, and the new version measures its own delta from there.

FIFO's principle is that **realized P&L accrues to whoever opened the lot**.
Under plain FIFO the entire gain lands on the *old* version when the new one
eventually closes — the opposite of the decided rule.

**Resolution: model the handover as a real transfer, not as an exception in
the money math.** A handover emits a synthetic pair of fills at the mark:
consume the old lots (realizing to the old version) and open equivalent lots at
the same price tagged to the new version. Then:

- `fifo`'s rule is untouched. No special case, no branch in the P&L
  arithmetic, nothing to keep in step with a second code path.
- It is deterministic and replayable: the transfer is a persisted row with a
  price and a `ts_ns`, so the leaderboard recomputes the identical number
  forever, which is the property the whole engine is built on.
- Partial exits after the handover behave correctly with no extra rule — the
  position re-based wholesale, so any later close matches new-version lots.

## Non-negotiable constraints (inherited)

- **Money is never a float.** `Decimal` throughout; the mark is a decimal
  string on the wire.
- **No LLM output in the order path.** This adds a version *label* to an order
  that is already gated; it grants nothing.
- **Determinism.** Same fills + same handovers → same P&L, always.
- **Additive only.** One nullable column, one optional request field, one new
  table. No proto change (attribution rides on `order_submissions`, which is
  core-api-local, not a bus topic), no `oms_orders` change, **no golden fixture
  touched**.

## Slice 1 — version the attribution key

### Schema

```sql
ALTER TABLE order_submissions ADD COLUMN strategy_version integer;  -- nullable
```

Nullable on purpose: every existing row predates this and must stay readable.
`(strategy_id, NULL)` is a legitimate, distinct bucket meaning *"attributed to
a strategy, version unrecorded"* — never silently folded into version 1.

### Request

`OrderRequest` gains `strategy_version: Option<i32>`, alongside the existing
`strategy_id`. `submit::db::write_ahead` persists it. bot-runtime sends the
version it booted with (R-BL5's pointer supplies it; until R-BL5 lands, it
sends `None` and behaviour is unchanged).

**Validation:** a `strategy_version` without a `strategy_id` is a caller bug —
reject at the boundary rather than storing an orphan, the same posture
`client_id::validate_optional` takes.

### Engine

`fifo::Fill.strategy_id: Option<String>` becomes an attribution key:

```rust
pub struct StrategyKey { pub id: String, pub version: Option<i32> }
```

`realized_pnl_by_strategy` returns `BTreeMap<StrategyKey, Decimal>`.

**The compatibility property, and it must be a test:** for any fill set with no
versions recorded, the per-key result summed by `id` is **byte-identical** to
today's per-`id` result. The leaderboard lists strategies, not versions, so it
sums across versions for its row — and that sum must not move for existing
data. Property-tested with proptest alongside the existing money tests.

### What the leaderboard shows

Unchanged: one row per strategy, `realized_pnl` summed across versions. The
finer key exists for R-BL5 and for a future per-version view; exposing it is
not in this slice.

## Slice 2 — the handover event (needs R-BL5's pointer)

### Schema

```sql
CREATE TABLE strategy_handovers (
    handover_id   bigserial PRIMARY KEY,
    instrument_id text    NOT NULL,
    from_id       text    NOT NULL,
    from_version  integer,
    to_id         text    NOT NULL,
    to_version    integer NOT NULL,
    qty           numeric NOT NULL,   -- signed: + long, − short
    mark_px       numeric NOT NULL,
    ts_ns         bigint  NOT NULL,
    created_at    timestamptz NOT NULL DEFAULT now()
);
```

### The mark

**The first bar close the new spec sees.** It is the same input the spec itself
acts on, so no gap is attributed to whichever version happened to be booting. A
live quote at boot would be more precise and less reproducible; reproducibility
wins, because this number is replayed by the leaderboard forever.

### The trap this must be built around

**Restart ≠ handover.** Pod evictions, crashes and ordinary deploys all restart
the process. Emitting a handover on "process started" would re-base on every
one of them and inflate the old version's attributed P&L without bound. The
event fires only when **the active version actually differs from the one the
previous process booted with** — which requires persisting the booted version,
not inferring it.

Write a test named for this. It is the single most likely way this feature
becomes wrong in production, and it is silent when it happens.

### Replay

`fetch_metrics` merges handovers into the fill stream, ordered by
`(ts_ns, order_id)` with handovers sorted deterministically against fills at
the same `ts_ns`. Each handover expands to two synthetic fills at `mark_px`:
one closing `qty` for `(from_id, from_version)`, one opening `qty` for
`(to_id, to_version)`.

Synthetic fills carry a `handover_id` rather than an `order_id`, and **must not
be counted as trades** anywhere that counts trades — they moved no money and
touched no broker.

## Honesty constraints on display

**The old version's figure is an attribution, not cash.** No money moves at the
mark; it will not tie to the broker's realized P&L, and the two will visibly
differ. Given how hard this codebase works to keep derived numbers from reading
as broker truth — the positions panel's three separate columns, B4-BL6's
`unknown` vs `0` — any surface showing it must label it attributed. Shipping
this without that label produces the next B4-BL6.

## Testing

- **proptest on the engine**, as the existing FIFO tests do: money arithmetic
  must never panic, and a handover at price `P` immediately followed by a close
  at `P` attributes **exactly zero** to the new version.
- The compatibility property in Slice 1 (sum-by-id unchanged for unversioned
  data).
- A handover at the same price as entry attributes the whole gain to the old
  version and zero to the new.
- Restart-without-version-change emits **no** handover (the trap above).
- A handover on a **short** attributes with the correct sign — this is where
  the sign errors live, and B4-C1 is a standing reminder that the short path
  gets less exercise than the long one.

## Not in scope

- Unrealized P&L. Realized only, as in the shipped FIFO design.
- Exposing per-version P&L on any screen.
  *Note, 2026-10-09:* now exposed, as UI review gap #34 (S14). The strategy
  page's "Realized P&L by version" card reads `GET /strategies/{id}/pnl` and
  carries the label this design requires: an ATTRIBUTED chip, plus a note
  that the figures will not tie to the broker. The unrecorded bucket is shown
  as "Version unrecorded", never v1. This line is kept as the scope of the
  2026-08-02 design, which did not build it.
- Deciding whether a strategy runs at all (R-BL5's residue: the pointer selects
  a version, not existence).
