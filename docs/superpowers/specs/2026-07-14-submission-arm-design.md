# Phase 2 Slice D — Submission Arm (design)

**Status:** approved 2026-07-14
**Branch:** `phase-2-submission` (stacked on `phase-2-risk`)
**Predecessors:** A (broker ingestion), B (OMS state machine), C (pre-trade risk engine)
**Spec lineage:** `2026-07-09-broker-ingestion-design.md`, `2026-07-11-oms-state-machine-design.md`,
`2026-07-11-risk-engine-design.md`

## Purpose

Slice D is the **write side** of the one order path
(`gateway → OMS → risk → Alpaca`). It is the first slice that *writes* to the
broker. It adds an HTTP intake surface to `core-api` that takes a proposed
order, runs it through slice C's pure risk engine, and — only on acceptance —
submits it to Alpaca, client-side-paced. It also exposes a protective
position-close. Rejections are recorded to a durable dead-letter trail.

Resulting broker order updates flow back through the existing path: Alpaca
`trade_updates` → slice A (`broker.order_updates.v1`) → slice B (OMS projection
+ `oms.order_events.v1`). **D does not project order state** — that stays B's
job. D records its own submission *intent*.

Non-negotiables this slice touches (CLAUDE.md): one order path; money never a
float; broker-side protection (brackets held at Alpaca); paper is default;
contracts additive-only; pace outbound broker calls client-side.

## Scope

**In scope**
- `POST /orders` — new-order intake → risk → submit.
- `POST /positions/{instrument_id}/close` — protective close,
  `sell min(ledger_qty, broker qty_available)`.
- Inline Alpaca REST sourcing of `MarketContext` (latest quote + clock).
- Client-side `RateGate` pacing on every outbound trading call.
- Asset-class rules: crypto uses GTC; crypto is always-open; slashed-symbol
  mapping via the registry.
- Rejection DLQ: durable Postgres table **and** a new `oms.rejections.v1`
  Kafka topic.
- Write-ahead submission ledger for idempotency and crash-safety.

**Out of scope (deferred, consistent with PLAN.md)**
- Redis last-value cache as the quote source → slice G.
- MFA / TOTP / CSRF on the intake endpoint → slice F (D is auth-stubbed).
- Cancel-all / flatten-all emergency controls → later phase-2 seed.
- Full reconciliation sweep of stale `pending` submissions → slice E.
- Bot origin attribution (`origin=BOT`) → phase 3 (bots). D is `MANUAL`.

## Key decisions

1. **Quote/context source = inline Alpaca REST.** On each order, D fetches the
   latest quote and market clock from Alpaca REST (paced through a `RateGate`,
   mirroring `feed-handlers/backfill.rs`), builds `MarketContext`, and runs
   risk. No new infrastructure; quote-dependent checks are fully live. Redis
   LVC wiring is deferred to G. The `context.rs` comment in slice C that
   mentions "the Redis last-value cache" describes that *future* wiring.
2. **Operation surface = place + close.** Both `POST /orders` and
   `POST /positions/{id}/close`. The close carries the legacy protective-close
   lesson (`min(ledger, qty_available)`, crypto GTC).
3. **Rejection DLQ = both.** A queryable `order_rejections` Postgres table
   (for later UI surfacing in H) **and** a new additive `oms.rejections.v1`
   topic (event-spine fan-out, `contracts first`).
4. **Intent ledger vs truth ledger.** D writes `order_submissions` — what we
   *asked* the broker to do. B's `oms_orders` remains the broker *truth*
   projection, fed by the A→B stream. Clean separation; D never writes
   `oms_orders`.
5. **`ledger_qty` from `oms_orders` net-filled**, not a materialized positions
   table (YAGNI): `Σ filled buys − Σ filled sells` for the instrument.

## Architecture — module layout

New tree under `services/core-api/src/submit/`:

| File | Responsibility |
|---|---|
| `submit/mod.rs` | module wiring, public `router()` + `SubmitState` |
| `submit/http.rs` | axum router + handlers `POST /orders`, `POST /positions/{instrument_id}/close`; auth-stubbed |
| `submit/context.rs` | build `MarketContext` from inline Alpaca REST (latest quote + clock); crypto → always-open |
| `submit/alpaca.rs` | trading REST client: `place_order`, `get_position`, `latest_quote`, `clock`; reqwest + `APCA-*` headers; `RateGate`-paced |
| `submit/order.rs` | **pure** `OrderRequest` → Alpaca order payload: asset-class rules (crypto GTC, slashed symbol via registry), bracket legs, side/type mapping |
| `submit/close.rs` | **pure** `min(ledger_qty, qty_available)` sizing |
| `submit/db.rs` | `order_submissions` write-ahead + `order_rejections` + net-position query over `oms_orders` |
| `submit/reject.rs` | record a `Decision::Reject` → table + `oms.rejections.v1` producer |

`core-api/src/main.rs` gains: build `SubmitState` (Alpaca client, pool,
producer, registry, risk limits), mount `submit::router()` onto the shared
axum app. Submission is env-gated (`SUBMIT_ENABLED`, default off — a stopped
service must survive a restart without auto-arming the write path) and requires
Alpaca creds; absent creds ⇒ intake disabled, health still served (mirrors the
OMS soft-fail).

The risk engine (C) stays pure and untouched: D sources the context and calls
`risk::evaluate`. No vendor call happens before risk accepts.

## Data flow

### `POST /orders`

1. Deserialize `OrderRequest` (C's DTO). Assign `client_order_id`:
   caller-supplied idempotency key if present, else a generated ULID.
2. **Write-ahead**: `INSERT INTO order_submissions (client_order_id PK, …,
   status='pending')` with `ON CONFLICT (client_order_id) DO NOTHING`. Zero
   rows affected ⇒ duplicate submit ⇒ return the prior result, never
   re-submit. (Alpaca's own `client_order_id` uniqueness is the broker-side
   backstop.)
3. Build `MarketContext` via inline REST (latest quote + clock; crypto
   always-open, crypto latest-quote endpoint).
4. `risk::evaluate(&req, &ctx, &registry)`.
   - **Reject** → record to DLQ (table + topic), `UPDATE` submission
     `status='rejected'`, return **HTTP 422** with the full violation list.
   - **Accept** → continue.
5. Map to Alpaca payload (crypto GTC, slashed symbol, bracket legs),
   `place_order` (paced). On vendor non-2xx: `UPDATE` submission
   `status='failed'`, **HTTP 502**, `submit_vendor_errors_total`.
6. `UPDATE` submission with `broker_order_id` + `status='submitted'`; return
   **HTTP 202** `{ client_order_id, broker_order_id }`. Fills flow back via
   A→B; D writes no `oms_orders` row.

### `POST /positions/{instrument_id}/close`

1. `ledger_qty` = net filled from `oms_orders`
   (`Σ filled buys − Σ filled sells` for the instrument).
2. `qty_available` = Alpaca `GET position` (paced).
3. `sell_qty = min(ledger_qty, qty_available)` — fee-shaved notional buys mean
   broker-available can be < ledger (LESSONS). If `sell_qty <= 0` ⇒ **HTTP 409**
   (nothing closeable).
4. Submit as a sell **market** order through the *same* place path (write-ahead
   + risk + paced submit). Crypto close uses **GTC** (DAY is rejected).

## Contracts, DB, idempotency

### New topic + proto (additive)

- Topic constant `oms.rejections.v1` in `crates/bus/src/topics.rs` (+ `ALL`).
- New proto message `orders.RejectionEvent` in the existing `orders` proto
  (additive within the `orders` package — CI proto-additive check stays green):
  `client_order_id`, `instrument_id`, request echo (the salient submitted
  fields), `repeated Violation { code (string), message }`, `ts_ns`.
- `impl BusMessage for RejectionEvent` — partition key = `instrument_id`,
  fallback `client_order_id` when empty.
- Registry entry for the new topic.

`ViolationCode` (C's enum) maps to a stable lowercase string on the wire
(`unknown_instrument`, `bad_size`, …) so the topic payload is language-neutral.

### New tables — migration `services/core-api/migrations/0002_submit.sql`

`order_submissions` (write-ahead intent ledger):
- `client_order_id TEXT PRIMARY KEY`
- `instrument_id TEXT`, `side SMALLINT`, `request JSONB` (echo of the intake)
- `broker_order_id TEXT NULL`
- `status TEXT` — `pending` | `submitted` | `rejected` | `failed`
- `http_status SMALLINT NULL`, `ts_submitted BIGINT`, `updated_at TIMESTAMPTZ`

`order_rejections` (audit):
- `id BIGSERIAL PK`, `client_order_id TEXT`, `instrument_id TEXT`
- `request JSONB`, `codes TEXT[]`, `messages JSONB`, `ts_ns BIGINT`,
  `created_at TIMESTAMPTZ`

Net position is a read aggregate over B's `oms_orders`; no new position table.

### Idempotency

Caller-supplied idempotency key → deterministic `client_order_id`; the
write-ahead INSERT is the dedup point *before* the vendor call. Absent a
caller key, a generated ULID gives a fresh id per request (single-click manual
UI; not retry-safe by construction — retry-safety requires the caller to
supply a stable key).

## Error handling

- **Money never float**: every size/price is a decimal string →
  `rust_decimal`; the Alpaca payload re-serializes decimals as strings.
- **Vendor failures** surface: non-2xx from `place_order`/`get_position` →
  submission `status='failed'`, HTTP 502, metered; never silently swallowed.
- **Crash-after-submit**: the write-ahead row is `pending` with no
  `broker_order_id`; the A→B stream still delivers the update keyed on
  `client_order_id`, and slice E later sweeps stale `pending` rows. D itself
  never double-submits (idempotent write-ahead).
- **Risk totality**: C is already proptested to never panic; D's mapping and
  sizing layers are pure and unit-tested; garbage intake yields a `Reject`
  (422), never a panic or an unchecked submit.
- **Pacing**: one shared `RateGate` across all outbound trading calls
  (paper ≈ 200 req/min); an SDK 429-retry hang is worse than waiting for a slot.

## Testing

- **Unit (pure, offline)**:
  - `order.rs` payload mapping — crypto GTC, slashed→canonical symbol,
    market/limit/stop/stop_limit, bracket legs, side/type.
  - `close.rs` `min()` sizing — fee-shave (avail < ledger), ledger < avail,
    zero/negative → nothing closeable.
  - `context.rs` — crypto always-open; equity clock open/closed mapping.
  - `reject.rs` — `ViolationCode` → stable wire string.
- **DB integration** (`#[ignore]`, `SUBMIT_TEST_URL`, `postgres:16`):
  write-ahead dedup (duplicate `client_order_id` → no second submit),
  rejection record persisted, net-position aggregate over `oms_orders`.
- **Live paper smoke** (real orders — careful; clean up after):
  1. Place a resting crypto limit via `POST /orders` → 202; confirm it reaches
     Alpaca and the update flows A→B onto `oms.order_events.v1`
     (protoc-verified).
  2. A deliberately oversized order → 422 + a row in `order_rejections` + a
     message on `oms.rejections.v1`.
  3. `POST /positions/{id}/close` on the crypto position → sells `min(...)`.
  - Creds from the gitignored `.env` (MCP creds are 401); paper base
    `https://paper-api.alpaca.markets`.
- **Gate**: `cargo fmt --all --check`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo test --workspace`,
  `python3 scripts/check_proto_additive.py`, `python3
  scripts/validate_contracts.py`.

## Rollout

One branch/PR (`phase-2-submission`, stacked on `phase-2-risk`), conventional
commits, no attribution trailer. Update PLAN.md phase-2 seed checkboxes on
completion. rust-reviewer pass before the slice is considered done; address all
HIGH/CRITICAL findings.
