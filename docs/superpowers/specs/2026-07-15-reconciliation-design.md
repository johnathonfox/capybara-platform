# Sub-project E — Order reconciliation (design)

Phase 2, slice E. Approved 2026-07-15. Companion decomposition in
`2026-07-09-broker-ingestion-design.md` (the A–H table); this spec covers
**E only**. Stacks on `phase-2-submission` (D), branch `phase-2-reconcile`.

## Purpose

Reconcile **broker order truth** (Alpaca REST) against local `oms_orders`
state, closing gaps left when a live `trade_updates` stream frame (A) or an
`oms.order_events.v1` produce (B) is lost. E is the durability safety-net the
slice-A error-handling section explicitly defers to: "reconciliation (E) is the
gap safety-net (broker-REST truth reconciled on reconnect/startup)."

E also resolves the **crash-after-submit** uncertainty D leaves behind: rows
stuck `pending` in `order_submissions` (D wrote the write-ahead intent, then the
process died before `mark_submitted`) are resolved to `submitted` or `failed`
against broker truth.

E is a pure gap-filler. It **never writes `oms_orders` directly** — it emits
`BrokerOrderUpdate` synthetics tagged `source = RECONCILE` onto the *same*
`broker.order_updates.v1` topic A publishes to, and B's existing
`oms::consume` state machine projects and dedups them. This preserves "one
interpreter": B remains the sole authority that mutates order state.

## Structural decisions (locked in brainstorming)

1. **Scope = reconciliation only.** Broker-REST-truth sweep + RECONCILE
   synthetics + stale-`pending` resolution. Emergency controls (cancel-all /
   flatten-all) are a *separate* phase-2 seed, deferred to their own slice or
   the gateway (G) admin surface — not built here.
2. **Placement = spawned inside `core-api`.** A third env-gated `tokio::spawn`
   in `core-api/main.rs` beside B's `oms::consume::run` and D's `submit::router`.
   Reuses D's already-built `TradingClient` (RateGate), `Registry`, `Producer`,
   and `PgPool`. KISS at dev scale; matches how B is spawned. No new binary or
   deploy manifest.
3. **Fetch breadth = broad rolling window.** Each sweep pulls
   `GET /v2/orders?status=all&after=<lookback>` — reconciling every recent
   broker order, catching lost fills/cancels even for orders we never saw a
   stream frame for. The *same* fetched list resolves D's `pending` rows by
   `client_order_id` (one fetch feeds both). Invariant: pending-grace ≪ lookback,
   so a `pending` row is always inside the fetched window (no per-order lookup).
4. **Shared rate budget.** Reconcile makes outbound broker REST calls, so per
   LESSONS ("pace *all* outbound broker calls client-side") the `RateGate` must
   be **global**. `main.rs` builds **one `Arc<TradingClient>`** (one internal
   `Mutex<RateGate>`) whenever submit *or* reconcile is enabled, shared by both
   D and E. Reconcile can run with submit off and vice-versa.
5. **No proto change.** `Source::RECONCILE = 2` was reserved by A. E fills it
   in; `check_proto_additive` passes trivially. `broker.order_updates.v1`'s
   `BusMessage` impl (partition key = `instrument_id`, fallback
   `broker_order_id`) is reused unchanged.

## The RECONCILE synthetic — idempotency

Key = **`recon:<order_ref>:<event>:<updated_at_ns>`**, where:
- `order_ref` = `client_order_id` if present, else broker `id`, else `"unknown"`
  (mirrors A's `order_ref` rule).
- `event` = the mapped event string (see status→event below).
- `updated_at_ns` = the broker order's own `updated_at` in ns — **content-
  addressed, not poll-stamped**.

Consequences:
- Re-polling an **unchanged** order yields the **identical** key → B's ledger
  (`oms_order_events` PK on `idempotency_key`) dedups → `Processed::Duplicate`
  no-op. Only a genuine broker-side transition (new `updated_at`) mints a fresh
  key and gets projected.
- The `recon:` prefix **never collides** with A's `stream:` namespace
  (design-doc invariant; the two are intentionally separate — E does not try to
  reconstruct A's exact key).
- B's monotonic `advances()` guard makes a reconcile of an *already-streamed*
  transition a `NoChange` (state already advanced; terminal absorbing).
  Reconcile only "wins" when it delivers a transition the stream **lost**.

At manual-trading volume (a handful of orders/day; a 24h window is tens of
orders) emit-all-and-let-B-dedup is cheap. A minor in-memory
`last_seen_updated_ns` watermark filters re-emitting orders unchanged since the
previous sweep within a process lifetime (optimization, not correctness — a
fresh process re-fetches the full lookback on startup).

## Status → event mapping (E's only interpretation)

A REST order object carries a **status**, not the **event** vocabulary B's
`status::status_for_event` consumes. `convert::rest_status_to_event` maps one to
the other — a thin translation onto B's existing vocabulary, **not** a fork of
the state machine:

| Alpaca REST `status`            | B event string  | B `Status`        |
|---------------------------------|-----------------|-------------------|
| `pending_new`                   | `pending_new`   | New               |
| `new`, `accepted`, `held`       | `accepted`      | Accepted          |
| `replaced`                      | `replaced`      | Accepted          |
| `partially_filled`              | `partial_fill`  | PartiallyFilled   |
| `filled`                        | `fill`          | Filled            |
| `canceled`                      | `canceled`      | Canceled          |
| `rejected`, `suspended`         | `rejected`      | Rejected          |
| `expired`                       | `expired`       | Expired           |
| everything else (`done_for_day`, `pending_cancel`, `pending_replace`, `calculated`, `stopped`, `accepted_for_bidding`, …) | — | skipped (`None`) |

Unmapped/transient statuses → `None` → the order is skipped this sweep (counted
`reconcile_skipped_status_total`), never emitted. This is deliberately
conservative: E only asserts terminal-ish and clearly-classifiable transitions;
transient states resolve themselves on a later sweep once they settle.

## Components — new module `services/core-api/src/reconcile/`

### `config.rs`
`ReconcileConfig::from_env() -> anyhow::Result<Option<Self>>`, gated on
`RECONCILE_ENABLED` (bool, default false → `Ok(None)`, mirrors
`SubmitConfig::from_env`). Fields:
- `interval: Duration` from `RECONCILE_INTERVAL_SECS` (default 60).
- `lookback: Duration` from `RECONCILE_LOOKBACK_SECS` (default 86400).
- `pending_grace_ns: i64` from `RECONCILE_PENDING_GRACE_SECS` (default 30) × 1e9.

Alpaca creds / base-urls / min-interval are **not** re-read here — the shared
`TradingClient` is built once in `main.rs` from the existing `ALPACA_*` /
`REST_MIN_INTERVAL_MS` env (see wiring).

### `convert.rs` *(pure — the heart; heavily unit-tested)*
- `struct AlpacaOrder` — serde deserialize of the REST order object. Lenient on
  unknown fields (intermediate vendor output; the strict-spec rule applies to
  *our* strategy spec, not vendor JSON). Money/qty fields are `Option<String>`
  (Alpaca quotes them). Captured fields: `id`, `client_order_id`, `symbol`,
  `asset_class`, `side`, `order_type`/`type`, `order_class`, `qty`,
  `filled_qty`, `filled_avg_price`, `limit_price`, `stop_price`, `position_qty`,
  `status`, `updated_at`, plus `raw` captured verbatim.
- `rest_status_to_event(status: &str) -> Option<&'static str>` — the table above.
- `rest_order_to_update(order: &AlpacaOrder, registry: &Registry, ts_recv_ns: i64) -> Option<BrokerOrderUpdate>`
  — returns `None` when the status is unmapped. Otherwise builds a
  `BrokerOrderUpdate` identical in shape to A's decoder output, using the SAME
  primitives (`marketdata::time::rfc3339_to_unix_ns`, decimal-string parse →
  canonical string or `""` when absent/unparseable, `registry.resolve("alpaca",
  symbol)` → canonical id else empty + preserved `venue_symbol`), with
  `source = Source::Reconcile as i32`, `event` = mapped string,
  `idempotency_key = "recon:<order_ref>:<event>:<updated_at_ns>"`,
  `ts_event_ns = updated_at_ns`, `raw` = the order's verbatim JSON.

### `pending.rs` *(pure — unit-testable without REST)*
```rust
enum PendingResolution { Submitted, Failed, Leave }
fn resolve_pending(
    row: &PendingRow,                    // { client_order_id, ts_submitted }
    broker_client_ids: &HashSet<String>, // client_order_ids present at broker this sweep
    grace_ns: i64,
    now_ns: i64,
) -> PendingResolution
```
- `broker_client_ids.contains(client_order_id)` → `Submitted`.
- else `now_ns - ts_submitted >= grace_ns` → `Failed`.
- else → `Leave` (too young; broker may still be acking).

### `sweep.rs` *(orchestration)*
- `reconcile_once(deps) -> anyhow::Result<SweepStats>`:
  1. `after_ns = now - lookback`; `orders = client.list_orders(after_ns, LIMIT)`.
  2. For each order → `rest_order_to_update` → on `Some`, `producer.send`;
     collect `client_order_id`s into a `HashSet`.
  3. Pending-sweep: `db::pending_submissions(pool)` returns `pending` rows; for
     each, `resolve_pending(...)` → `mark_submitted` (broker id from the fetched
     order) / `mark_status("failed")` / leave.
  4. Return `SweepStats { orders_seen, updates_emitted, pending_submitted,
     pending_failed }` + record metrics.
- `run(deps, interval) -> !`: `loop { if let Err(e) = reconcile_once(&deps) { warn+metric }; sleep(interval) }`. Hand-rolled loop (no ticker abstraction in the codebase; matches feed-handlers).

### `submit/alpaca.rs` — one new client method
```rust
pub async fn list_orders(&self, after_ns: i64, limit: u32)
    -> Result<Vec<serde_json::Value>, VendorError>
```
`GET {trading_base}/v2/orders?status=all&after=<rfc3339>&limit=<limit>&direction=asc`,
RateGate-paced (`self.pace().await`), `self.auth(...)`, same error mapping as
`place_order` (non-2xx → `VendorError::Status`). Returns raw `Value`s so the
low-level client stays ignorant of reconcile types (consistent with its
existing primitive-returning style); `convert.rs` parses each. `after_ns`
formatted to RFC3339-Z via a small helper. `LIMIT` const (500); if a page
returns `== limit`, log `reconcile_page_truncated_total` (pagination is a
documented follow-up, not built — tens of orders/day never hits it).

### `submit/db.rs` — one new query (co-located with the `order_submissions` fns)
```rust
pub struct PendingRow { pub client_order_id: String, pub ts_submitted: i64 }
pub async fn pending_submissions(pool: &PgPool) -> Result<Vec<PendingRow>, sqlx::Error>
// SELECT client_order_id, ts_submitted FROM order_submissions WHERE status = 'pending'
```
Reuses the existing `mark_submitted` / `mark_status` for resolution.

## Wiring — `services/core-api/src/main.rs`

Refactor the client construction so pacing is global:
1. Build `Arc<Registry>`, `Arc<bus::Producer>` once (already done for D).
2. If `SubmitConfig` is `Some` **or** `ReconcileConfig` is `Some`, build one
   `Arc<TradingClient>` from the shared `ALPACA_*` / `REST_MIN_INTERVAL_MS` env
   (extract a tiny `alpaca_client_from_env()` helper, or inline). Pass the Arc
   to both D's `SubmitState` and E's reconcile deps.
3. Spawn E when `ReconcileConfig` is `Some` and pool present:
   `tokio::spawn(reconcile::run(deps, interval))`.
D's existing behavior is preserved when reconcile is off; E boots independently
when submit is off (health-only service still serves).

## Data flow

```
[periodic, RECONCILE_ENABLED]
  TradingClient.list_orders(after = now - lookback)      (shared RateGate w/ D)
    -> Vec<serde_json::Value>   (real Alpaca order objects)
    -> rest_order_to_update(order, registry, now)  [pure]
         -> Option<BrokerOrderUpdate { source = RECONCILE, key = "recon:<ref>:<event>:<updated_ns>" }>
    -> Producer::send -> broker.order_updates.v1
         -> B oms::consume -> db::process -> oms_orders   (dedup on idempotency_key)
  pending-sweep (same fetched list):
    order_submissions WHERE status = 'pending'
      client_order_id present at broker -> submit::db::mark_submitted(broker_id)
      absent & age >= grace             -> submit::db::mark_status("failed")
      absent & age <  grace             -> leave
```

## Error handling — every failure contained; the loop never dies

- REST fetch fails → `error` + `reconcile_fetch_errors_total`, skip this sweep,
  retry next interval.
- Unparseable order object → `warn` + `reconcile_malformed_total`, skip that
  order, continue the sweep (never abort the batch).
- Unknown symbol → `instrument_id` empty (same as A), still emit (order state
  matters even for an unlisted symbol); counted
  `reconcile_unknown_instrument_total`.
- Producer send failure → `warn` + `reconcile_produce_errors_total`, continue
  (next sweep retries; content-addressed key makes retry a safe dedup).
- Unmapped status → skip, `reconcile_skipped_status_total`.
- Pending-sweep DB error → `error`, continue (retried next sweep).
- Success metrics: `reconcile_sweeps_total`, `reconcile_orders_seen`,
  `reconcile_updates_emitted`, `reconcile_pending_resolved{outcome}`.

## Testing

- **Unit (AAA), `convert.rs`:** `rest_status_to_event` for every Alpaca status
  (mapped + unmapped→None); `rest_order_to_update` on **real captured** REST
  order JSON — filled crypto (slashless resolve), canceled equity, rejected;
  key content-addressing (two converts of one order → identical key); unknown
  symbol → empty `instrument_id`, `venue_symbol` preserved; unmapped status →
  `None`; money → canonical decimal string, absent → `""`; RFC3339-Z parse.
- **Unit (AAA), `pending.rs`:** present→Submitted; absent+old→Failed;
  absent+young→Leave; boundary at exactly `grace_ns`.
- **Golden:** freeze a captured real `GET /v2/orders` response
  (`services/core-api/tests/fixtures/` + `PROVENANCE.md`) → assert the produced
  `BrokerOrderUpdate` batch byte-matches a frozen `expected_reconcile.json`;
  `GOLDEN_RECONCILE=1` regenerates; mutation-tested; offline in
  `cargo test --workspace`.
- **DB integration (gated `#[ignore]`/env, real Postgres):** seed `oms_orders`
  missing a fill + a `pending` `order_submissions` row (+ its broker order in an
  injected fake order list) → run convert → `oms::db::process` for each + the
  pending-sweep → assert `oms_orders` now reflects the fill and the pending row
  is resolved. Exercises E→B integration without live REST.
- **Live paper smoke:** place a real paper order, let it fill; DELETE the local
  `oms_orders` row (simulate a lost stream event) → run one reconcile sweep →
  assert the fill re-projects into `oms_orders` and a RECONCILE-source update
  lands on `broker.order_updates.v1` (protoc-decoded). Pending-sweep: insert a
  `pending` `order_submissions` row for the real broker order → resolves to
  `submitted`; a bogus pending row aged past grace → resolves to `failed`.

## Definition of done

`fmt` / `clippy -D warnings` / `test --workspace` / `check_proto_additive`
(no proto change — passes trivially) / `validate_contracts` all green; unit +
golden + DB-integration tests present; live paper smoke proves lost-stream-event
recovery **and** pending resolution. One PR (#16) stacked on
`phase-2-submission`, branch `phase-2-reconcile`.

## Out of scope (designed-around, not built here)

Emergency cancel-all / flatten-all (separate seed); REST pagination beyond one
500-order page (logged if hit); reconciling *positions* (only orders here —
position truth follows from projected fills); auth (F) on any admin surface
(none added here).
