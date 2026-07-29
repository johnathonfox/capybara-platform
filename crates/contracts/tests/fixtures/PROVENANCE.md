# Golden fixture provenance

`gateway_ws_frames.ndjson` — **real captured wire frames**, never hand-written
(CLAUDE.md / docs/legacy/LESSONS.md rule).

- Source: this platform's own gateway client websocket (`GET /ws`,
  `services/gateway/src/ws.rs`), captured as an ordinary websocket client —
  exactly the bytes a browser receives. The gateway has no capture tee; a
  general one is a separate slice.
- Captured: 2026-07-29 ~01:24 UTC by running
  `GATEWAY_TEST_REDIS=redis://localhost:6399 GATEWAY_CAPTURE_OUT=<repo>/crates/contracts/tests/fixtures/gateway_ws_frames.ndjson cargo test -p gateway --test capture_ws -- --ignored --nocapture`
  (`services/gateway/tests/capture_ws.rs`), with the gateway commit at
  `0897f12` — i.e. **after** the SP3 Branch 2 gateway fixes (findings I1, I2,
  I7; see `git log --oneline` on this branch), so these frames pin the
  corrected wire, not the old one.
- **Not a k3d/Tilt capture.** This ran natively: a throwaway `redis:7`
  container (`capy-gw-test-redis`, port 6399, left over from the prior SP3
  Branch 2 tasks) plus the gateway's `ws_route`/`WsState` spun up in-process
  by the test harness, plus a mock `/auth/me` (same shape as
  `services/gateway/tests/ws_it.rs`'s). No k3d, no OMS, no Kafka, no Alpaca —
  this branch's constraints ("read-only branch: nothing may place, modify,
  cancel, or close an order; do not contact a broker; drive state through
  local Redis/Kafka only") rule out both the brief's rung 1 (place a real
  paper order) and standing up the full broker/Kafka order-flow stack.
- **How order/position content was produced — read this carefully.** The
  gateway's own `run_orders`/`run_quotes` bus consumers
  (`services/gateway/src/ingest.rs`) end a decoded bus event by writing it to
  the Redis LVC via `gateway::lvc::set_*`
  (`set_quote`/`set_order`/`set_position`/`add_order_id`), then
  `tx.send(ServerMsg::...)` on the in-process broadcast channel. Those two
  writes are the *outputs*, not the whole function: `run_orders` also
  computes the position delta first (`resolve_old_position`, prior-order
  reads, the unknown-side refusal), and that computation is **not** exercised
  by this capture. The harness supplies already-computed LVC state and
  performs those two output steps directly, standing in for both the
  Kafka-consumer decode and the delta computation —
  authorized for this task as "a legitimate way to get real orders and
  positions into the gateway so it emits real frames," since frames produced
  by the real gateway from real LVC state are real wire frames; frames typed
  by hand are not. From LVC-write onward, every byte in this file was
  produced by unmodified production code: `ws_route`, `WsState`,
  `Conflator`, `snapshot::build`, and `ServerMsg`'s `Serialize` impl, sent
  over a real TCP websocket to a real `tokio-tungstenite` client. What is
  *not* real is the **provenance of the order/quote/position content**: it
  did not arrive via `broker.order_updates.v1` from Alpaca in this run — it
  was seeded directly into Redis by the capture harness. The `order.update`
  fill values (BTC-USD.X 0.001 @ 65806.2) are modeled on this platform's own
  previously-verified live paper fill (see project memory "Order path
  verified live paper") for realism, not copied from a broker response
  captured in this session.
- Subscribe frame sent: `{"type":"subscribe","instruments":["AAPL.US","BTC-USD.X"]}`.
- Frames: 6 total — 1 `snapshot` (2 quotes, 1 order, 2 positions), 1
  `quote.update`, 1 `order.update`, 1 `position.update`, 1 `pong`, 1 `error`
  (from an intentionally malformed client frame, to exercise that real path
  too).
- Order flow: no order was placed against any broker (disallowed on this
  branch). One order (`capy-capture-0001`, BTC-USD.X) was seeded into the
  LVC as `accepted` before subscribing (appears in the `snapshot`), then
  transitioned to `filled` via the same write-then-broadcast sequence
  `ingest::run_orders` uses, producing the `order.update` frame. The
  `position.update` frame reflects the net-qty change that fill would cause.
  **Not captured: a frame that travelled the full
  `broker.order_updates.v1` → `oms.order_events.v1` → `run_orders` path.**
  Reason: this branch is read-only and may not contact the broker or place
  an order; that end-to-end path is out of scope here. A follow-up capture
  through the full order path is recommended before any UI decision is made
  purely on the *fact that a fill occurred* rather than on its wire shape —
  the wire shape itself (this fixture) is already pinned and real.
- No API key, API secret, Alpaca account number, or session cookie appears in
  any frame (checked line by line with `cat -A` and a
  `grep -inE 'api[_-]?key|secret|token|password|account|cookie|session|bearer|authoriz'`
  pass before committing — zero matches. The mock cookie used to open the
  socket, `session=valid-capture`, is a harness-local literal accepted only
  by the harness's own mock `/auth/me`; it is not a real session and does
  not appear in the captured frames themselves).
- Money fields are decimal strings throughout (`"231.14"`, `"0.001"`,
  `"65806.2"`, ...), never JSON numbers — checked against CLAUDE.md principle
  #4.
- Format: one raw websocket text frame per line, verbatim, not
  re-serialized — a captured fixture's value is the bytes the server sent.

Consumed by:
- `crates/contracts/tests/ws_golden.rs` — every frame must deserialize into
  the shared `contracts::ws` types.
- `services/web-ui/src/ws/protocol.rs` (`mod tests`), added in SP3 Branch 2
  Task 5 — every frame must deserialize into web-ui's `ServerMsg` and fold
  into `MarketState` without losing a row.

Regenerate with the command in the "Captured" bullet above (a throwaway
`redis:7` on port 6399 must be reachable first). Regenerating is a **new
capture**, never an edit: do not hand-modify a line in this file.
