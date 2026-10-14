# `F-15`: `DATA_SOURCE` decides which environment holds the Alpaca market-data socket

**Date:** 2026-10-14, 12:29–12:33 ET, regular session.
**Host:** `capybara-paper` (devbox overlay, `DATA_SOURCE=live_paper`).
**Build:** `7709032` (feed-handlers, deployed 12:29 ET; it carries `07fcad8`, the F-15 change).
**Driver:** this session, through the deploy job and the `paper-run` job's
read-only `md-status` scenario
([38598781633](https://github.com/johnathonfox/capybara-platform/actions/runs/38598781633)).
No order was sent for this check.

## What the fix does

feed-handlers reads `DATA_SOURCE` once at boot (`config::DataSource`):
- unset, or anything but `live`, `live_paper`, `replay`, `golden_replay` or
  `none`, stops the service;
- any label other than `live` or `live_paper` opens no Alpaca market-data
  socket (the equities stream and its REST backfill, and Alpaca crypto
  trades), whatever flags or credentials are present. `/feeds` records those
  feeds as disarmed with reason `data_source`.

Not gated: the broker order-update stream, and the public crypto venues
(`CRYPTO_VENUES` alone). An Alpaca 406 "connection limit exceeded" is an
ERROR naming F-15 and counted in `feed_connection_limit_refused_total`.

CI checks the overlays (`scripts/check_overlay_policy.py`):
- every overlay has a valid label;
- each live label is held by one overlay at most;
- an overlay with `none` sets no `CRYPTO_VENUES`.

## What was observed

**CI, on the five rendered overlays** (`contracts` job of deploy run
[38596748991](https://github.com/johnathonfox/capybara-platform/actions/runs/38596748991)):
`check_overlay_policy.py` and its new unit test both passed. The labels are:

| Overlay | `DATA_SOURCE` |
|---|---|
| local | replay |
| ci | golden_replay |
| devbox | live_paper |
| livebox | none |
| prod | live |

**The paper host, the account's one `live_paper` environment.** `/feeds`
from the new pod:

| Feed | Armed | Why not |
|---|---|---|
| `alpaca_equities` | yes, running, `tape: sip` | — |
| `alpaca_trade_updates` | yes, running | — |
| `crypto_venues` | no | `flag_off` (`CRYPTO_VENUES` unset here) |
| `alpaca_crypto_trades` | no | `flag_off` (`ALPACA_CRYPTO_ENABLED=false` here) |

- No feed was disarmed with reason `data_source`, so the live label opens
  sockets as it should.
- `feed_connection_limit_refused_total` was 0.
- The deploy's own check read the pod log: "feed authenticated and
  subscribed" on `wss://stream.data.alpaca.markets/v2/sip`. By 12:33 ET it
  had produced 35,677 trades.

## What is not shown live

**The refusing half.** No running environment carries a non-live label with
credentials:
- `local` is the operator's laptop;
- `ci` and `livebox` hold no Alpaca keys.

It is proven offline instead:
- `DataSource::parse` units: every label, plus unset, empty, wrong case and
  unknown values;
- the main test pins which feeds `DATA_SOURCE` governs (the two Alpaca
  market-data feeds; not the order stream, not the venues);
- `reason_line` words the disarm on the Feeds page;
- `is_connection_limit` recognises Alpaca's 406 as the SDK words it.

**`local`'s change takes effect at its next restart** on this build. It
then holds no live SIP socket: its broker stream and public crypto venues
still connect, and nothing replays into it yet (slice 3 of the design).

Account left flat: 0 positions, 0 open orders.
