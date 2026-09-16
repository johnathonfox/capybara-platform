# A version flip drains in-flight orders before exiting (#107)

## Claim

Verified against main at 62e0b84. `services/bot-runtime/src/main.rs` spawned
the active-pointer watcher, and when `active_watch::watch` returned it called
`std::process::exit(0)` directly. `HttpOrderSink::submit` holds a
`common::shutdown::Critical` across each order unit, including a PostFill
`Exit`'s cancel-the-stop-then-close, but a `Critical` only matters to a drain,
and only the SIGTERM path (`common::server`) ran one. So a flip landing between
the cancel and the close exited with the stop cancelled and nothing closed.

## Fix

- `common::shutdown::stop(service)`: `begin()` then `drain()` within
  `drain_budget()` (moved here from `common::server`, which now calls it), with
  the same logging. `Drain::stop` is the instance form.
- `bot_runtime::active_watch::watch_then_stop`: `watch`, then `stop`. `main`
  calls it before `exit(0)`, so the flip takes the same drain as SIGTERM.
- Review follow-up: `driver::on_closed_bar` returns before anything else once
  `common::shutdown::is_stopping()` (counted in
  `bot_bars_skipped_stopping_total`), so a bar closing during the drain -- after
  SIGTERM or a flip -- starts no new order unit on the outgoing version.

## Evidence

- `services/bot-runtime/tests/version_flip_drain.rs` (its own binary, because
  it drives the process-wide drain): holds the critical section an Exit holds,
  flips the pointer, and asserts the watcher has NOT returned 1.5s later, then
  returns `Drained` once the section is released.
  Before (`watch_then_stop` = `watch` only, today's behaviour): FAILED, "the
  watcher returned -- and main exits -- while an Exit was between cancelling
  the stop and closing the position". After: passes.
- Same binary, `a_bar_that_closes_while_stopping_starts_no_new_order_unit`:
  with stopping set, a bar whose equity would trip the daily-loss kill makes no
  core-api call and submits nothing. Before the guard: FAILED with
  `[Exit { AAPL.US }, Halt { DailyLossKill }]` submitted.
- `common`: `stop_marks_stopping_and_waits_for_a_held_section`.
- `cargo test -p bot-runtime -p common` green; workspace clippy `-D warnings`
  (forced recheck of 20 crates) and `cargo fmt --check` clean.

Scope note: the drain waits for the unit in flight, as SIGTERM's does. A halt
already flattening several symbols when stopping begins takes one critical
section per symbol, so the drain can complete between two of them; the
untouched positions keep their broker-held protection. Same as SIGTERM.

## Live paper — run 2026-09-16, 19:13-19:16 ET

Run against the Alpaca PAPER account with exclusive use; it was flat
beforehand (0 positions, 0 open orders). Crypto, so everything fills
after hours.

**Rig.**
- core-api from this branch as a plain binary (throwaway TimescaleDB
  container `g3-live`, database `trading148`), `SUBMIT_ENABLED=true`,
  `AUTH_ENABLED=true` with a locally generated `BOT_SERVICE_TOKEN`.
- A fault proxy in front of it that forwards every call and, for `POST
  /positions/{id}/cancel-orders`, forwards at once (the broker cancel
  HAPPENS) and then holds the response 8s. That parks the bot exactly between
  cancelling its stop and sending the close, which is the window in #107.
- A harness binary built from bot-runtime (not committed; source below) that
  runs the REAL `HttpOrderSink` `Exit { BTC-USD.X, PostFill }` through the
  proxy and, while that unit is in flight, ends the process the way `main`
  does on a version flip: `before` = `active_watch::watch` then `exit(0)`
  (main at 62e0b84), `after` = `active_watch::watch_then_stop` then `exit(0)`
  (this branch). The registry is in-process and reports the pointer already
  moved. So the sink, core-api, the broker and the exit path are real; the
  full bot-runtime binary (Kafka bars, registry pointer) is not.

**Position.** Bot market buy 0.0004 BTC via core-api → filled at $75,769.47,
broker qty 0.000399 (fee in kind). The ledger has no stream here, so its fill
row was inserted by hand at 0.000399 (the #91 staging recipe). Protective
`stop_limit` sell 0.000399 (stop $70,000, limit $69,500) placed via core-api:
broker `qty_available` 0, one open order.

**Before (main's exit path):**

```
harness +0.00s exit unit START (PostFill: cancel stop, then close)
harness +1.00s pointer moved; main@62e0b84 exits NOW
proxy 16:14:45.668 -> POST /positions/BTC-USD.X/cancel-orders
proxy 16:14:46.050 <- 200 {"canceled":1,"failed":0}
proxy 16:14:54.050 client GONE before the answer to .../cancel-orders
```

Broker afterwards: position BTCUSD 0.000399 OPEN, open orders `[]`, the stop
`canceled_at 23:14:46Z`. No close was ever sent. That is the #107 failure,
reproduced live: a position with its protection cancelled and nothing closing
it.

**After (this branch), stop re-armed first (qty_available 0 again):**

```
harness +0.00s exit unit START (PostFill: cancel stop, then close)
proxy 16:15:23 holding the cancel response 8.0s
proxy 16:15:31.270 answered .../cancel-orders
proxy 16:15:31.270 -> POST /positions/BTC-USD.X/close
proxy 16:15:31.986 <- 202 {"broker_order_id":"a392d429-…","status":"submitted"}
harness +9.10s exit unit FINISHED
common::shutdown "in-flight critical sections drained" (23:15:31.987Z)
harness +9.10s pointer moved; drained: Drained; exiting
```

The pointer flip was seen at ~1s, as before, but the process did not exit
until the unit finished. The close order `a392d429` filled: market sell
0.000399 at $75,767.53.

**Final account state (broker read 19:15:45 ET):** positions `[]`, open orders
`[]`. Flat.

**Not proven live:** the `is_stopping` bar skip in `on_closed_bar` (it needs
the Kafka bar loop; covered by the integration test above), and the unmodified
bot-runtime binary end to end.

Harness source, for re-running (drop into `services/bot-runtime/examples/`):

```rust
use std::time::Instant;
use bot_runtime::core_api_client::{CoreApiError, HttpCoreApiClient};
use bot_runtime::registry_client::{RegistryClient, RiskState};
use bot_runtime::sink::{HttpOrderSink, OrderAction, OrderSink, Protection};
use rust_decimal::Decimal;

struct Flipped; // RegistryClient: active_version -> Ok(Some(2)); every other method Ok(default)

#[tokio::main]
async fn main() {
    common::telemetry::init();
    let mode = std::env::args().nth(1).expect("before|after");
    let url = std::env::var("CORE_API_URL").unwrap(); // the proxy
    let token = std::fs::read_to_string(std::env::var("BOT_TOKEN_FILE").unwrap()).unwrap();
    let mut sink = HttpOrderSink::new(HttpCoreApiClient::new(url, token.trim().into()), "g3-verify-148".into(), Some(1));
    tokio::spawn(async move {
        sink.submit(OrderAction::Exit { symbol: "BTC-USD.X".into(), protection: Protection::PostFill }).await;
    });
    match mode.as_str() {
        "before" => bot_runtime::active_watch::watch(&Flipped, "g3", Some(1), 1).await,
        _ => { bot_runtime::active_watch::watch_then_stop(&Flipped, "g3", Some(1), 1).await; }
    }
    std::process::exit(0);
}
```
