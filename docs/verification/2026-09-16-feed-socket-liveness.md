# A dead market-data socket is noticed and replaced (#108)

**Date:** 2026-09-16 · **Issue:** #108

## Defect

- `crypto.rs` ran `connect_async` outside its handshake timeout, so a TCP or TLS
  handshake that black-holed hung the venue task forever.
- Once connected, neither the crypto venue read (`ws.next()`) nor the Alpaca
  stream read (`next_with_raw`) had any deadline. A peer or middlebox that
  silently dropped the connection left the task waiting forever: no error, no
  reconnect, and `/healthz` / `/readyz` stayed green because they only check
  clock drift.

## Fix

- The crypto venue's connect **and** subscribe now both sit inside
  `HANDSHAKE_TIMEOUT`.
- `liveness::next_frame` wraps the steady-state read. After
  `FEED_IDLE_PROBE_SECS` (default 30) with no frame, it probes the peer. If
  no frame arrives within `FEED_PROBE_ANSWER_SECS` (default 10), the socket is
  declared dead, the session ends with an error, and the existing
  reconnect-with-backoff loop takes over.
  - A crypto venue is probed with a websocket Ping; RFC 6455 obliges a Pong.
  - The Alpaca data stream is probed with a repeat of its (idempotent)
    subscribe; Alpaca answers every subscribe with its `subscription` list.
- Silence is probed rather than treated as death, because a plain idle timeout
  would reconnect a **healthy** equity feed every time the market goes quiet
  (overnight IEX sends nothing for hours).
- Metrics: `feed_liveness_probes_total{feed}`, `feed_liveness_dead_total{feed}`.

Deliberately not done:
- **Health checks:** a feed that is waiting to reconnect does not flip
  `/readyz`. The task now heals itself, and feed-handlers serves no traffic,
  so failing readiness would add restart churn and no signal the reconnect and
  dead-socket counters don't already give.
- **Broker trading stream (`broker_stream.rs`):** not in the issue, and not
  probed. The SDK's `listen_trade_updates` reads the NEXT frame and requires it
  to be `listening`, so an order update arriving in that window would be
  consumed and lost. That needs an SDK change first.

## Evidence

Real `feed-handlers` binary, the equity Alpaca feed and a Coinbase-shaped venue
both pointed at a local fake websocket (dummy credentials, no vendor
connection), `FEED_IDLE_PROBE_SECS=5`, `FEED_PROBE_ANSWER_SECS=3`, 40 s.

**Black hole:** after 3 s the peer stops sending and stops reading, with the
socket left open.

```
origin/main: connections opened in 40 s: alpaca=1 coinbase=1        (hung on the dead socket)
this branch: connections opened in 40 s: alpaca=4 coinbase=5
    feed_liveness_dead_total{feed="alpaca_data"} 3
    feed_liveness_dead_total{feed="coinbase"} 4
```

**Quiet but alive:** the peer sends no trades but answers probes.

```
this branch: connections opened in 40 s: alpaca=1 coinbase=1        (no reconnects)
    feed_liveness_probes_total{feed="alpaca_data"} 7
    feed_liveness_probes_total{feed="coinbase"} 7
```

**Websocket upgrade never answered:** a TCP listener accepts and never replies.

```
origin/main: coinbase dialled 1 time(s) in 40 s
this branch: coinbase dialled 4 time(s) in 40 s
```

Unit tests (virtual time) in `liveness.rs`:
- a chatty peer is never probed;
- a quiet peer that answers stays connected;
- a peer that ignores the probe is declared dead after exactly idle + answer.

## Review follow-up

**The probe is answered by Alpaca itself.** On the test stream
(`wss://stream.data.alpaca.markets/v2/test`, symbol FAKEPACA; `.env` paper key,
no credential printed), three identical `subscribe` messages on one connection,
held 0.6 s:

```
subscribe #1: reply={T: subscription, trades: [FAKEPACA], quotes: [], bars: []} after 74 ms
subscribe #2: reply={T: subscription, trades: [FAKEPACA], quotes: [], bars: []} after 72 ms
subscribe #3: reply={T: subscription, trades: [FAKEPACA], quotes: [], bars: []} after 73 ms
```

A repeat of the held subscription is acknowledged every time, so a quiet feed
answers its probe and is not torn down. The real IEX/SIP and crypto endpoints
were not dialled (one connection per key; the armed k3d feed holds it). They
are the same v2 stream protocol, but that is inference, not a measurement.

**`next_with_raw` is cancel-safe** under the timeout that races it. With
auto-reconnect off (as feed-handlers runs it), it awaits only `ws.next()`
(alpaca-rs-client 0.4.1 `src/stream/data.rs:696-727`), and the JSON parse after
that is synchronous. A partially read frame lives in the socket, not the future:
tungstenite 0.30 keeps undecoded bytes in `FrameCodec::in_buffer`
(`protocol/frame/mod.rs:104-106`) and a fragmented message in
`WebSocketContext::incomplete` (`protocol/mod.rs:369-370`), and
tokio-tungstenite 0.30 `poll_next` (`lib.rs:303`) only calls `read()` on that
state. Dropping the pending future loses nothing; the next call resumes the
frame. (The SDK auto-reconnect branch awaits a reconnect and is not cancel-safe;
it is disabled here.)
