# Sub-project A — Broker order-update ingestion (design)

Phase 2, slice A. Approved 2026-07-09. Companion decomposition: Phase 2
("manual trading") splits into A–H (see below); this spec covers **A only**.

## Purpose

Hold the Alpaca trading `/stream` socket, decode **real** `trade_updates`
frames into a normalized `BrokerOrderUpdate`, and publish them to a new
`broker.order_updates.v1` topic — faithfully, never dropping a frame — so the
OMS (B), reconciliation (E), and audit can consume broker truth off the bus.
Ships independently of the OMS; verified by a real-frame golden replay test.

## Phase 2 decomposition (context; only A is built here)

| # | Sub-project | Lives in | Depends on |
|---|---|---|---|
| **A** | Broker ingestion — `trade_updates` → `broker.order_updates.v1` | feed-handlers + marketdata | contracts |
| B | OMS state machine — consumes A, emits `oms.order_events.v1` | core-api | A |
| C | Pre-trade risk engine — validators, DLQ, proptest | core-api | B |
| D | Broker submission arm — order submit + RateGate + asset rules | core-api | B, C |
| E | Reconciliation job — broker REST truth, `RECONCILE` synthetics | core-api/batch | A, B |
| F | Auth — MFA/TOTP, CSRF double-submit, rate limiting | core-api | — |
| G | Gateway fan-out — snapshot-then-stream, typed ws events | gateway | B, F |
| H | Web UI (React) — login, watchlist, ticket, positions, blotter | web/ | F, G |

## Structural decisions (locked in brainstorming)

1. **Delivery = bus topic**, not in-process. A publishes normalized updates to
   `broker.order_updates.v1`; the OMS consumes via manual-commit (like the
   consolidator). Decouples A from B, makes A independently
   capture/replay/golden-testable now, lets reconciliation subscribe. Cost
   accepted: +1 topic/proto, +1 bus hop on the fill feedback path (negligible
   for manual trading; fills are not latency-critical the way market-data →
   bot is).
2. **Host binary = feed-handlers.** The `trade_updates` stream is a read-only
   vendor websocket; it belongs where the other vendor sockets and the
   handshake/backoff/capture-tee machinery already live ("only feed-handlers
   and batch jobs touch vendors"). Order *submission* is the write side and
   stays in core-api (sub-project D) — a clean read/write split.
3. **Fixtures = captured real paper frames** (never hand-written; lesson #1).
   As part of A we place real paper orders and tee the resulting frames.

## Contract: `contracts/proto/broker.proto` (new, additive-only v1)

`package broker.v1;` — reuses `orders.v1.Side`.

```proto
enum Source {
  SOURCE_UNSPECIFIED = 0;
  STREAM = 1;      // live trade_updates (sub-project A)
  RECONCILE = 2;   // reserved: REST-truth synthetics (sub-project E)
}

message BrokerOrderUpdate {
  string event = 1;             // raw Alpaca event verbatim; never enum-narrowed
  string idempotency_key = 2;   // stream:<order_ref>:<event>:<ts_event_ns>
  Source source = 3;            // STREAM in A
  string broker_order_id = 4;   // Alpaca order id
  string client_order_id = 5;   // our order_id echo (Alpaca client_order_id)
  string instrument_id = 6;     // registry-normalized; empty if unknown
  string venue_symbol = 7;      // raw broker symbol (e.g. SOLUSD), for audit
  orders.v1.Side side = 8;
  string order_type = 9;        // normalized lower-case
  string order_class = 10;      // normalized lower-case (bracket/oco/simple)
  string qty = 11;              // decimal-as-string; empty when absent/unparseable
  string filled_qty = 12;
  string filled_avg_price = 13;
  string limit_px = 14;
  string stop_px = 15;
  string position_qty = 16;
  string execution_id = 17;     // fills/partial_fills only
  int64 ts_event_ns = 18;       // from `at`/`timestamp` (RFC3339-Z aware)
  int64 ts_recv_ns = 19;
  string raw = 20;              // original JSON frame verbatim (audit/reprocess)
}
```

`crates/bus`: add `BROKER_ORDER_UPDATES = "broker.order_updates.v1"` to
`topics.rs` + `ALL`; `BusMessage` for `BrokerOrderUpdate` with partition key =
`instrument_id`, falling back to `broker_order_id` when the instrument is
unknown (so unknown-symbol updates still key deterministically).

## Decoder: `crates/marketdata/src/broker_orders.rs`

Co-located with `alpaca.rs`; pure and unit-testable. The trading `/stream`
sends **per-message** frames keyed on a `stream` field (not the `T`-tagged
batch array the market-data feed uses), so this mirrors the single-message
`parse_quote` shape, not `decode_trade_batch`:

```
decode_order_update(text, registry, ts_recv_ns)
    -> Result<Option<BrokerOrderUpdate>, OrderUpdateError>
```

- `{"stream":"authorization","data":{"status":"authorized",...}}` → `Ok(None)`;
  `status != "authorized"` → `Err(OrderUpdateError::AuthRejected)` (operator-visible).
- `{"stream":"listening",...}` → `Ok(None)`.
- `{"stream":"trade_updates","data":{...}}` → `Ok(Some(update))`.
- unparseable / unexpected shape → `Err(OrderUpdateError::Malformed)`.

Normalization rules (each maps to a legacy lesson + a test):

- **No `event_id`** → synthesize `stream:<order_ref>:<event>:<ts_event_ns>`,
  stable across re-decode; `order_ref = client_order_id` if present else
  `broker_order_id`. (§1, §2)
- **Money/qty are quoted strings** → parse to `Decimal` at the boundary to
  validate; emit canonical decimal string; unparseable/empty → empty string
  ("absent"). (§1, §4)
- **Slashless crypto** (`SOLUSD`) → `registry.resolve("alpaca", venue_symbol)`
  → canonical id (`SOL-USD.X`); equities passthrough. Unknown → `instrument_id`
  empty, `venue_symbol` preserved, counted (never dropped). (§3)
- **RFC3339 trailing `Z`** → `marketdata::time::rfc3339_to_unix_ns`. (§5)
- **Never narrow `event`** — preserve the raw string; the OMS decides which
  events it acts on. Forwarding everything is the direct antidote to the §1
  "unhandled event silently dropped" trap.

## Socket task: `services/feed-handlers/src/broker_stream.rs`

Reuses the Phase-1 stream pattern (`backoff.rs`, `capture`, `Producer`):

- Connect `ALPACA_TRADING_STREAM_URL` (paper default
  `wss://paper-api.alpaca.markets/stream`).
- **JSON-text** auth handshake wrapped in a **10s timeout** — Alpaca's trading
  `/stream` silently ignores msgpack binary frames, so an un-timed handshake
  hangs forever (§1). Then `{"action":"listen","data":{"streams":["trade_updates"]}}`.
- 1s→30s exponential backoff, reset **only on a clean connect**; fresh socket
  per retry; **full re-listen** after every reconnect (subscriptions reset on
  disconnect — §2).
- Capture-tee every raw frame to `CAPTURE_PATH` when set (shared NDJSON format).
- Each frame → `decode_order_update` → `Producer::send` → `broker.order_updates.v1`.
- Gated on trading creds **and** `BROKER_STREAM_ENABLED` (default **off**, so an
  operator stop survives a restart — §2). Creds/flag absent → task disabled,
  service boots health-only (mirrors the equities feed gating).

Wired in `feed-handlers/src/main.rs` beside `stream::run` and
`spawn_crypto_venues`.

## Replay + golden test

`tools/replay` invokes the **same** `decode_order_update`, threading the
captured `ts_recv_ns`, so replay reproduces identical updates from identical
wire bytes. Golden test (`tools/replay/tests/` or a feed-handlers test):
replay a captured real `trade_updates` NDJSON fixture → assert byte-identical
`BrokerOrderUpdate`s vs a frozen `expected_updates.json`; `GOLDEN_UPDATE=1`
regenerates; mutation-tested to confirm it can fail; runs offline in
`cargo test --workspace`. Fixtures under `tools/replay/tests/fixtures/` with a
`PROVENANCE.md` (how/when captured, paper account, order actions).

## Data flow

```
Alpaca /stream (wss, JSON)
  -> broker_stream  (handshake+listen+backoff+capture-tee)
  -> decode_order_update(registry)
  -> BrokerOrderUpdate
  -> Producer -> broker.order_updates.v1
  -> [ OMS (B) | reconcile (E) | audit ]   (later slices)
```

## Error handling

- Malformed frame → `warn` + `broker_stream_malformed_total`, continue.
- Unknown symbol → `broker_stream_unknown_instrument_total`, forward with empty
  `instrument_id` (order state matters even for an unlisted/legacy symbol).
- Auth rejected mid-handshake → `error` + metric; back off and retry.
- Producer send failure → log + `broker_stream_produce_errors_total`. Alpaca's
  `trade_updates` has **no offset/ack**, so a producer failure risks loss on the
  stream alone. Two guarantees compensate: the **capture-tee NDJSON is the
  durable audit record**, and **reconciliation (E) is the gap safety-net**
  (broker-REST truth reconciled on reconnect/startup). This makes E an explicit
  downstream dependency for full durability — A alone is at-least-once-best-effort
  on the wire, exactly as the fill feedback path was in the legacy system.

## Fixture capture plan (real frames)

Now (market closed, ~9pm ET): crypto market buy → real `fill` frame (24/7);
equity limit + cancel → `new`/`accepted`/`canceled`; a bad-symbol order →
`rejected`. Short RTH follow-up: equity market buy → `partial_fill`/`fill`.
Orders placed on the Alpaca **paper** account (via the Alpaca MCP tools or raw
REST) purely to generate frames for capture — this is a capture activity, not
the product order path (D). Freeze all as the golden set.

## Out of scope (designed-around, not built here)

OMS state machine + emitting `oms.order_events.v1` (B); reconcile REST job +
`RECONCILE` synthetics (E — enum/namespace reserved now); order submission (D).
Equity `partial_fill`/`fill` capture may trail into an RTH follow-up; crypto
fill captured now.

## Testing summary

- Unit (AAA) on `decode_order_update`: real captured no-`event_id` `accepted`;
  slashless crypto `fill`; malformed-money → absent; unknown symbol → empty
  `instrument_id`, counted; control frames → `None`; auth-fail → `Err`.
- Idempotency: two decodes of one frame → identical key; `stream:` / `recon:`
  namespaces never collide.
- Golden replay in CI, mutation-tested.
- (proptest deferred to the risk engine, C.)

## Definition of done

`fmt` / `clippy -D warnings` / `test --workspace` / `check_proto_additive`
(broker.proto is new, so additive check passes trivially) / `validate_contracts`
all green; real captured fixture + golden test in CI; live paper smoke: the
feed handler authenticates to the trading stream and publishes decoded updates
from real paper orders.
