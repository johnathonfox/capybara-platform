# Replay plays crypto captures and labels what it plays (#112)

**Date:** 2026-09-16 · **Issue:** #112

## Defect

`tools/replay` dispatched only the `alpaca` and `alpaca_orders` capture tags.
The crypto feed's `alpaca_crypto` tag fell through to "unknown venue source",
so a crypto capture replayed to zero trades — even though
`source_for_capture_tag` had a crypto arm that nothing could reach. Every
replayed equity trade was stamped `ALPACA_SIP`, so played-back frames landed in
`md_trades` / `md_bars_1m` looking exactly like live tape, although
`market.v1.Source` has had `REPLAY = 8` "tools/replay playback" all along.

## Fix

`route(tag)` sends `alpaca` and `alpaca_crypto` to the trade decoder (one wire
shape, one decoder). Every replayed trade carries `Source::Replay`; which feed
captured a frame is still in the capture's own `source` tag. The golden tests
are unchanged: they call `decode_trade_batch` with the live feed's source,
because what they pin is the live decode path.

## Evidence

Real `replay` binary on the committed REAL captures, onto a throwaway Redpanda,
decoding `Trade.source` off `md.trades.v1`:

origin/main (`62e0b84`):

```
alpaca_crypto_trades.ndjson: by source = {}      frames_skipped_source 2, trades_produced 0
                             "unknown venue source in capture; skipping frame" source=alpaca_crypto
alpaca_iex_trades.ndjson:    by source = {1: 289}   (ALPACA_SIP)
```

This branch:

```
alpaca_crypto_trades.ndjson: by source = {8: 2}     trades_produced 2
alpaca_iex_trades.ndjson:    by source = {8: 289}   (REPLAY)
```

Unit tests: `every_trade_feed_tag_routes_to_the_trade_decoder`,
`a_crypto_capture_replays_to_trades_stamped_as_replay` (the real crypto
fixture). Golden `replaying_the_captured_day_yields_byte_identical_candles`,
the crypto golden and the broker golden all still pass unchanged.

## Note: a pinned backtest bar source excludes replayed data

`PROMOTION_BACKTEST_BAR_SOURCE` pins the backtest gate to one `source`. Replayed
trades, and the bars built from them, now carry `REPLAY` (8), so a gate pinned
to `1`/`2`/`9` reads no replay-seeded bars. Seeding a backtest from a capture
means leaving the variable unset (or pinning `8`). The two are mutually
exclusive by design: that is what makes a replayed tape distinguishable.
