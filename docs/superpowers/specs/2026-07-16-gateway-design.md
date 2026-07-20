# Phase 2 Slice G — websocket gateway (design)

**Status:** approved design (2026-07-16). Branch `phase-2-gateway`, stacked on
`phase-2-auth`.

**Goal.** The single client-facing edge of the trading core: a dashboard opens
one authenticated websocket, receives a **snapshot** of what it subscribes to,
then **streams typed deltas** — `quote.update`, `order.update`,
`position.update` — with quotes conflated to ~10 Hz/symbol (OVERVIEW:
tick-to-pixel <250 ms; DECISIONS §11: dashboards get snapshot-then-stream, bots
get full rate). Read-only fan-out; it never writes to the order path.

This is the `services/gateway` service (today a bare `common::run("gateway")`
stub). Slice H's React UI is the first consumer.

## Structural decisions (settled)

1. **WS auth = forward the cookie to core-api `GET /auth/me`.** On ws-upgrade
   the gateway calls core-api's `/auth/me` with the client's `session` cookie
   (a safe GET, no CSRF needed); 200 → allow the upgrade, 401 → reject.
   Authentication stays centralized in slice F; the gateway needs no Postgres
   and no knowledge of the sessions schema.
2. **Delta fan-out = in-process `tokio::sync::broadcast`; Redis holds the LVC.**
   Redis is the last-value cache (the snapshot source of truth, per the
   recorded architecture). Deltas fan out in-process to connected clients.
   Redis pub/sub for cross-replica deltas is an additive change deferred until
   multiple gateway replicas are real (single dev-scale instance today).
3. **Scope = subscribe + snapshot + stream mechanism only.** The client picks
   instruments per connection (the functional watchlist). A persisted per-user
   watchlist is deferred to H/a later slice. Single-operator: all orders and
   positions belong to the one authenticated user, so there is no per-user
   order filtering.
4. **No proto/contract/bus change.** The gateway is a new *consumer* on
   existing topics and a new HTTP/ws surface. Nothing under `contracts/`
   changes.
5. **Money is never a float.** Quote/mid/qty/price cross the ws as the same
   decimal strings they carry on the bus; `rust_decimal` only where arithmetic
   is needed (position netting).

## New dependencies

`axum` (with the `ws` feature) for the server; `redis` (already workspace,
`tokio-comp`) for the LVC; `reqwest` (workspace, rustls) for the `/auth/me`
call; `bus`, `contracts`, `marketdata`, `common`, `serde`, `serde_json`,
`rust_decimal`, `tokio`, `tracing`, `metrics`, `thiserror`, `futures-util`.
Dev: `tokio-tungstenite` (ws test client, already a workspace dep).

## Architecture / data flow

```
 md.quotes.v1 ─┐
 md.crypto_mid.v1 ─┼─ bus::Consumer tasks ─→ write Redis LVC ─→ broadcast Delta ─┐
 oms.order_events.v1 ─┘                          (+ derive position)              │
                                                                                  ▼
 client ws ── auth (/auth/me) ── subscribe{instruments} ── snapshot (read LVC) ── conflated stream
```

Three `bus::Consumer<M>` tasks (group `gateway`, auto-commit — the LVC is a
regenerable cache, no exactly-once needed):

- **Quote** (md.quotes.v1) → `lvc:quote:<inst>` = latest top-of-book; broadcast
  `Delta::Quote`.
- **CryptoMid** (md.crypto_mid.v1) → `lvc:cryptomid:<inst>` = latest global mid;
  broadcast `Delta::Quote` (crypto quotes carry `mid`, empty bid/ask).
- **OrderEvent** (oms.order_events.v1) → `lvc:order:<order_id>` = latest order
  projection, add the id to `lvc:orders`; recompute the instrument's net
  position (`lvc:position:<inst>`); broadcast `Delta::Order` and, if the net
  changed, `Delta::Position`.

**Positions** are derived, not sourced: net qty per instrument =
Σ(signed latest `filled_qty`) over that instrument's orders (buy +, sell −),
using each order's *latest cumulative* `filled_qty` (not a per-event sum). Pure
function over the order projections.

## Redis LVC keys (all values JSON; money as decimal strings)

| Key | Value |
|-----|-------|
| `lvc:quote:<instrument_id>` | `{bid_px,bid_sz,ask_px,ask_sz,ts_ns}` |
| `lvc:cryptomid:<instrument_id>` | `{mid,venue_deviation_bps,venue_count,ts_ns}` |
| `lvc:order:<order_id>` | order projection (id, instrument, side, status, qty, filled_qty, avg_fill_px, ts_ns) |
| `lvc:orders` | Redis SET of known `order_id`s (for snapshot enumeration) |
| `lvc:position:<instrument_id>` | net qty decimal string |

Cold-start note: the LVC is an authoritative *cache*; on a cold gateway with an
empty Redis, orders/positions warm as events flow (quotes warm within a tick).
Seeding the initial orders/positions snapshot from core-api's `oms_orders` on
startup is a deferred follow-up, not in G.

## WS protocol (`GET /ws`)

All frames are JSON text. **Client → server:**

- `{"type":"subscribe","instruments":["AAPL.US","BTC-USD.X"]}` — replaces the
  connection's instrument set; triggers a fresh snapshot.
- `{"type":"ping"}` — server replies `{"type":"pong"}` (heartbeat).

**Server → client:**

- `{"type":"snapshot","quotes":[…],"orders":[…],"positions":[…]}` — sent right
  after each subscribe, read from the LVC for the subscribed instruments (plus
  all orders/positions — single operator).
- `{"type":"quote.update","instrument_id":…,"bid_px":…,"bid_sz":…,"ask_px":…,"ask_sz":…,"mid":…,"ts_ns":…}`
  (equity fills bid/ask; crypto fills `mid`; absent fields are empty strings).
- `{"type":"order.update","order_id":…,"instrument_id":…,"side":…,"status":…,"qty":…,"filled_qty":…,"avg_fill_px":…,"ts_ns":…}`
- `{"type":"position.update","instrument_id":…,"net_qty":…}`
- `{"type":"error","message":…}` for a malformed client frame (the connection
  stays open).

## Conflation

Each connection has its own send task with: a `broadcast::Receiver<Delta>`, a
per-symbol `pending: HashMap<instrument, QuoteUpdate>`, and a ~100 ms tick
(`CONFLATE_MS`, ~10 Hz). Quote deltas for subscribed instruments overwrite the
pending entry (that overwrite *is* the conflation); order/position deltas for
subscribed instruments are sent immediately. On each tick the pending quotes
flush (one per symbol) and clear. A slow client that lags the broadcast channel
receives a `Lagged` signal → the gateway drops to the latest values (a
conflated dashboard tolerates gaps); it never back-pressures ingest, and each
client is isolated on its own task + receiver.

## Auth on upgrade

The ws route reads the `session` cookie from the upgrade request and calls
`GET {CORE_API_URL}/auth/me` forwarding that cookie. 200 → proceed to
`ws.on_upgrade`; anything else → `401` before upgrading. No secret is logged.
The gateway never sees the password/TOTP/session internals — only pass/fail.

## Config — `GatewayConfig::from_env`

- `KAFKA_BROKERS` (default `localhost:9092`)
- `REDIS_URL` (default `redis://localhost:6379`)
- `CORE_API_URL` (default `http://localhost:8080`)
- `CONFLATE_MS` (default 100)
- `WS_MAX_INSTRUMENTS` (default 100 — cap a connection's subscription set)

The gateway is read-only fan-out, so it is not env-gated on/off (unlike the
dangerous-write arms D/E). It degrades gracefully: if Redis/Kafka/core-api are
unreachable, `/healthz` still serves and the ws returns errors rather than
crashing.

## Module layout — `services/gateway/src/`

- `config.rs` — `GatewayConfig::from_env`.
- `events.rs` — `ClientMsg` / `ServerMsg` / `Delta` enums + serde (decimal
  strings, `#[serde(tag="type")]` with the dotted names).
- `lvc.rs` — Redis key builders + JSON codecs + typed get/set/enumerate.
- `positions.rs` — pure `net_position(orders) -> Decimal` and the per-event
  update helper.
- `ingest.rs` — the three consumer loops (LVC write + broadcast).
- `auth.rs` — `authenticate(core_api_url, cookie_header) -> bool` via `/auth/me`.
- `ws.rs` — the axum ws handler: auth gate, receive loop (subscribe/ping),
  send loop (snapshot + conflated stream).
- `snapshot.rs` — build a `snapshot` message from the LVC for a subscription.
- `main.rs` — connect Redis, spawn consumers, build the router, `run_service`.
- `lib.rs` — module registration (a lib target so tests can reach the pure
  modules).

## Error handling

- `thiserror` in library modules; `anyhow` only at the binary edge.
- A consumer that hits a decode error logs + counts (`gateway_decode_errors_total`)
  and continues (never crash the loop on one bad frame).
- A Redis error on write logs + counts and continues (the broadcast still
  fires; the LVC just misses that update).
- Never log secrets (the forwarded cookie is never logged).
- A malformed client ws frame → an `error` message, connection stays open.

## Testing

- **Unit (pure):** `events` serde round-trips (client subscribe parse; each
  server event serializes with decimal strings and the dotted `type`, no
  float); `positions::net_position` (buy−sell over cumulative filled_qty;
  latest-per-order not per-event-sum; sell-side sign; out-of-order status);
  `lvc` key builders + JSON codec round-trips; the conflation coalesce logic
  (latest quote per symbol wins within a tick).
- **Integration (gated, real Redis):** LVC write→read round-trip for
  quote/order/position; snapshot assembly from a seeded LVC.
- **WS end-to-end (gated):** an axum test server + a `tokio-tungstenite`
  client: (1) upgrade with no/invalid cookie → 401 (mock `/auth/me`); (2) with
  a valid cookie → subscribe → receive a `snapshot`; (3) publish a quote to the
  broadcast/consumer → client receives a `quote.update`; (4) an order event →
  `order.update` + `position.update`. Money asserted as decimal strings.
- **Live smoke:** full stack (Redpanda + Redis + core-api with `AUTH_ENABLED` +
  gateway). Log in via core-api to get a session cookie; open the ws to the
  gateway with that cookie; subscribe to an instrument; drive a quote (synth or
  feed-handlers) → see `quote.update`; place a paper order via core-api → see
  `order.update` then `position.update`; confirm an unauthenticated ws → 401.

## Definition of done

Full offline gate green (fmt, `clippy --workspace -D warnings`, `test
--workspace`, `validate_contracts`, `check_proto_additive` — the last two prove
no contract drift); gated Redis + ws integration tests pass; opus whole-branch
review clean; live smoke passes; PLAN.md slice-G box checked with the smoke
result; one PR stacked on `phase-2-auth`.
