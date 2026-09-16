# Trade corrections and cancels reach stored trades and bars (#113)

**Date:** 2026-09-16 · **Issue:** #113

## Defect

`marketdata::alpaca::decode_trade_batch` skipped every element whose tag was
not `t`, so Alpaca's trade corrections (`T:"c"`) and cancels/errors (`T:"x"`)
were dropped. A busted or corrected print kept its original price and size in
`md_trades` and in its minute's `md_bars_1m` high/low/volume, which is what
backtests, the factory and bot warm-up read.

## Fix

- **Contract (additive):** `market.v1.TradeCorrection` + `TradeCorrectionKind`
  on a new topic `md.trade_corrections.v1`. A correction names the original
  print by the key `md_trades` is unique on (instrument, source, ts_event, seq)
  and carries the replacement print. It is a separate message, not a re-sent
  `Trade`, so a trade consumer can never double-count the replacement.
- **Normalizer:** `decode_trade_batch` returns `corrections`. An `x` action it
  cannot classify is counted malformed, not guessed.
- **Feed handler / replay:** produce them.
- **Consolidator:** stores them (`md_trade_corrections`, migration 0003) and
  `corrections::apply_window` removes the named prints, inserts replacements,
  and rebuilds the affected bars from what `md_trades` then holds. It runs after
  the correction, trade AND bar flushes, so the result does not depend on which
  lands first. A bar `md_trades` cannot rebuild (REST backfill bars) is left
  alone. Bars already published on the bus are deliberately not rewritten.

## Evidence

Inputs are **doc-derived, not golden fixtures**: no correction or cancel frame
has been captured off the wire. Shapes are from Alpaca's "Real-time Stock Data"
page and match the field set alpacahq/alpaca-trade-api-go decodes.

Real `replay` + `consolidator` binaries, throwaway Redpanda and TimescaleDB.
Capture: AAPL prints seq 1 @100.00×10, seq 2 @150.00×7, seq 3 @101.00×5; then a
cancel of seq 2 and a correction of seq 3 → seq 4 @101.25×5.

origin/main (`62e0b84`):

```
replay: trades_produced 3            (the c/x frames vanish)
md_trades:  1 | 100.0 | 10
            2 | 150.0 | 7
            3 | 101.0 | 5
md_bars_1m: 100.0 | 150.0 | 100.0 | 101.0 | 22 | 3
```

This branch:

```
replay: trades_produced 3, corrections_produced 2
md_trades:  1 | 100.0  | 10
            4 | 101.25 | 5
md_bars_1m: 100.0 | 101.25 | 100.0 | 101.25 | 15 | 2
md_trade_corrections rows: 2
```

`services/consolidator/tests/corrections_it.rs` (5 tests, TimescaleDB): late
cancel rebuilds the bar; a correction landing before its print and its bar
still applies, and redelivery changes nothing; a REST bar is left alone;
busting a minute's only print removes its bar; a duplicated correction in one
batch does not wedge the flush. Mutations checked: skipping the apply fails 3
tests; dropping the "backed bar" guard fails the REST-bar test.

## Not fixed here: the SDK drops the live frame first

`alpaca-rs-client` 0.4.1 models a correction as `i/p/s` + `oi/op/os/ot`, not the
documented `oi op os ci cp cs`. `MarketDataStream::next_with_raw` parses the
whole batch before returning the raw text, and a documented-shape correction
fails that parse:

```
c: Err(Error("missing field `p`", line: 1, column: 288))
x: Ok(1)
```

So on the LIVE path a correction currently ends the feed session (and loses the
rest of its batch) before this code sees it. The platform half is complete and
proven through replay; the live half needs the SDK's `StreamCorrection` fixed
and released. Cancels (`x`) already parse.
