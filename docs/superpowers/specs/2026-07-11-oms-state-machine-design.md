# Sub-project B — OMS state machine (design)

Phase 2, slice B. Companion to slice A (broker ingestion,
`2026-07-09-broker-ingestion-design.md`). This spec covers **B only**.

## Purpose

Consume `broker.order_updates.v1` (slice A's faithful broker-order-update
stream), maintain the **authoritative per-order state machine** in Postgres, and
emit `orders.OrderEvent` on `oms.order_events.v1` for every lifecycle event.
Ships and is verified independently of the risk engine (C), the submission arm
(D), and the gateway (G).

This is the money-critical core: the *one order path*'s state of record. LLMs
never touch it; it is deterministic and idempotent.

## Key insight — B needs neither the gateway nor D to be testable

Every `BrokerOrderUpdate` carries the full order identity: `client_order_id`
(our order id, echoed by the broker), `broker_order_id`, `instrument_id`,
`side`, `order_type`, `qty`, and the broker's **cumulative** `filled_qty` /
`filled_avg_price`. So B reconstructs and advances order state **purely from
broker truth**: the first update for an order id creates it; later updates
advance it. Order *origination* (the gateway → risk → submit path) is slices
C/D; B is a pure downstream projector of broker truth, so it is testable now
from slice A's output alone.

## Structural decisions

1. **Lives in `core-api`** (per the Phase 2 decomposition). `core-api` is an
   empty Phase-0 stub today; B is its first real subsystem. A new `oms` module
   holds a pure core (status mapping + state fold) and the I/O shell (DB +
   consume loop + producer).
2. **State is durable in Postgres; the wire is best-effort.** `oms_orders` is
   the authoritative current-state projection; `oms_order_events` is an
   append-only audit log **and** the idempotency ledger (UNIQUE on
   `idempotency_key`). `oms.order_events.v1` is an at-least-once notification
   stream — consumers stay idempotent (LESSONS §2). A full transactional-outbox
   relay is deferred; the `oms_order_events` row is already the durable record a
   relay/reconcile (E) can replay from.
3. **Idempotent by construction.** Slice A's `idempotency_key`
   (`stream:<order_ref>:<event>:<ts_event_ns>`) is the dedup key. Reprocessing a
   redelivered update is a no-op via `INSERT … ON CONFLICT DO NOTHING`.
4. **The pure core is separated from I/O.** `status.rs` and `state.rs` are pure
   and exhaustively unit-tested; `db.rs`/`consume.rs` are the thin shell. The
   same fold is exercised by an offline A→B golden test.

## Contract: reuse `orders.proto` (no new proto)

B emits the existing `orders.v1.OrderEvent` (already defined, Phase 1) on the
existing `oms.order_events.v1` topic. No contract change — this slice is purely
additive *behavior*. Field population:

- `order_id` = `client_order_id` (ours; the idempotency key for downstream).
- `broker_order_id`, `instrument_id`, `side` (parsed "buy"/"sell" → `Side`),
  `qty`, `filled_qty`, `limit_px`, `avg_fill_px` (= broker cumulative
  `filled_avg_price`) from the update.
- `status` = mapped `Status` (below). `origin` = `MANUAL` (see decisions).
- `strategy_id` = "" (set when `origin = BOT`, Phase 3).
- `reason` = the raw broker `event` on REJECTED/CANCELED/EXPIRED (audit).
- `ts_ns` = the update's `ts_event_ns`.

## Pure core

### `oms/status.rs` — event string → Status

Maps Alpaca's raw `event` (never enum-narrowed by A) to `orders.v1.Status`:

| broker `event` | Status |
|---|---|
| `pending_new` | NEW |
| `new`, `accepted`, `replaced` | ACCEPTED |
| `partial_fill` | PARTIALLY_FILLED |
| `fill` | FILLED |
| `canceled` | CANCELED |
| `rejected` | REJECTED |
| `expired` | EXPIRED |
| `done_for_day`, `pending_cancel`, `pending_replace`, `stopped`, `calculated`, `suspended`, `order_cancel_rejected`, `order_replace_rejected`, any unknown | *informational — no status* |

Statuses carry a **monotonic rank**: `NEW(1) < ACCEPTED(2) < PARTIALLY_FILLED(3)
< terminal(4)` where terminal = {FILLED, CANCELED, REJECTED, EXPIRED}. A
transition to a **lower-or-equal** rank is rejected (out-of-order/duplicate/late
frame), except that PARTIALLY_FILLED→PARTIALLY_FILLED is allowed so successive
partial fills accumulate. Terminal is absorbing: once terminal, all further
transitions are ignored. This makes the machine robust to Kafka at-least-once
redelivery and cross-partition interleaving without trusting frame order.

### `oms/state.rs` — the fold

```
apply(current: Option<OrderState>, update: &BrokerOrderUpdate) -> Outcome
```

- `OrderState` = the projected order (order_id, broker_order_id, instrument_id,
  side, status, qty, filled_qty, avg_fill_px, limit_px, reason, ts_ns).
- `Outcome` = `{ next: OrderState, emit: Option<OrderEvent> }`.
- Rules: an informational event updates bookkeeping (broker_order_id, ts) but
  emits nothing and does not change status. A ranked event that passes the
  monotonic guard advances status, refreshes filled_qty/avg_fill_px from the
  update's cumulative fields, and emits an `OrderEvent`. A guard-rejected event
  is a no-op (`emit = None`) — logged/counted by the shell, never a crash.
- Pure and total: malformed/empty fields degrade (side "" → `SIDE_UNSPECIFIED`),
  never panic.

## I/O shell

### `migrations/0001_oms.sql`

- `oms_orders`: `order_id text PK`, `broker_order_id text`, `instrument_id
  text`, `side smallint`, `status smallint`, `origin smallint`, `qty numeric`,
  `filled_qty numeric`, `avg_fill_px numeric` (nullable), `limit_px numeric`
  (nullable), `reason text`, `ts_ns bigint`, `updated_at timestamptz default
  now()`. Money is NUMERIC, never float.
- `oms_order_events`: `idempotency_key text PK`, `order_id text`, `event text`
  (raw broker event), `status smallint`, `ts_ns bigint`, `processed_at
  timestamptz default now()`. Append-only; the PK is the dedup ledger and the
  audit trail.

### `oms/db.rs`

Mirrors `consolidator::db`: discrete `PG*` env parts (no password in a URL),
pooled connect, `sqlx::migrate!`. Plus the two operations, in one transaction
per update:
1. `INSERT INTO oms_order_events (…) ON CONFLICT (idempotency_key) DO NOTHING`
   → `rows_affected == 0` means **duplicate**: short-circuit, commit offset,
   done.
2. `SELECT … FROM oms_orders WHERE order_id = $1 FOR UPDATE` → `apply(...)` →
   `INSERT … ON CONFLICT (order_id) DO UPDATE` the projection.
3. Commit tx; then produce the `OrderEvent` (if any); then commit the Kafka
   offset.

### `oms/consume.rs`

`Consumer::<BrokerOrderUpdate>::subscribe_manual` on group `oms-order-state`,
mirroring `persist::run_loop`: recv → process-in-tx → produce → `commit()`.
Consume/produce/DB errors back off and retry; the offset is committed only after
the tx commits, so a crash reprocesses and dedups (at-least-once). Metrics
`oms_*` (orders_created, transitions, duplicates_skipped, informational_skipped,
consume/db/produce errors).

### `main.rs`

Connect DB, run migrations, spawn the consume loop; DB-unreachable-at-boot →
log + health-only (mirrors consolidator/feed-handlers soft-fail).

## Testing

- **Unit (pure, AAA):** every `event`→`Status` mapping; monotonic guard rejects
  regressions; terminal is absorbing; successive `partial_fill`s accumulate
  `filled_qty`; unknown/informational events emit nothing; `apply` on a fresh
  order id creates it; side/qty degrade, never panic.
- **Idempotency:** applying the same update twice yields one emit; the second is
  a guard/ledger no-op.
- **A→B offline golden:** decode slice A's committed 9-frame fixture
  (`tools/replay/tests/fixtures/alpaca_trade_updates.ndjson`) through
  `decode_order_update`, fold each through `apply`, and assert the emitted
  `OrderEvent` sequence byte-matches a frozen golden (`GOLDEN_UPDATE=1`
  regenerates). Ties A→B, fully offline, in CI.
- **DB integration (Postgres-gated):** feed a lifecycle sequence through the
  real `db.rs` tx path; assert `oms_orders` projection and `oms_order_events`
  dedup. Gated like `consolidator`'s `migrations_it`.
- **Live smoke:** feed-handlers (A) + core-api (B) + Redpanda + Postgres; place
  a paper order; assert an `OrderEvent` on `oms.order_events.v1` and the correct
  `oms_orders` row.

## Out of scope (later slices)

Order origination / gateway intake and risk validation (C), submission to Alpaca
+ rate pacing + asset rules (D), reconciliation REST truth + `RECONCILE`
synthetics (E — B already consumes any `source`, so E's synthetics flow through
unchanged), auth (F), fan-out (G), UI (H). No new proto; `oms.order_events.v1`
and `orders.OrderEvent` already exist.

## Definition of done

`fmt` / `clippy -D warnings` / `test --workspace` / `validate_contracts` green;
pure state machine unit-tested; A→B offline golden in CI; live paper smoke shows
a real order producing a correct `OrderEvent` and `oms_orders` row.
