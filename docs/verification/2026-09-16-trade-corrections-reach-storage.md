# Trade corrections and cancels reach stored trades and bars (#113)

**Date:** 2026-09-16 · **Issue:** #113 · revised after review of PR #149

## Defect

`marketdata::alpaca::decode_trade_batch` skipped every element whose tag was
not `t`, so Alpaca's trade corrections (`T:"c"`) and cancels/errors (`T:"x"`)
were dropped. A busted or corrected print kept its original price and size in
`md_trades` and in its minute's `md_bars_1m` high/low/volume, which is what
backtests, the factory and bot warm-up read.

## What names a print: the trade id is per exchange

Alpaca's market-data OpenAPI describes a trade's `i` as **"Trade ID sent by the
exchange"** (docs.alpaca.markets/reference/stocktrades-1, fetched 2026-09-16).
The real-time page lists `i` as "trade ID" and `x` as "exchange code where the
trade occurred". Neither page, nor alpacahq/alpaca-trade-api-go
(`marketdata/entities.go`, `type Trade`), says anything wider about uniqueness.

An id is therefore not provably unique across exchanges, so a correction names
a print by `(ts_event, instrument_id, source, exchange, seq)`:
- `Trade` gained `exchange` (field 8), and `md_trades` gained a nullable
  `exchange` column.
- A correction or cancel without an exchange is malformed.
- A stored print whose exchange differs from the correction's, or is NULL (every
  row written before migration 0004), is never touched.

**Pre-existing, not changed here:** `md_trades`' unique key is still
`(ts_event, instrument_id, source, seq)`. Two exchanges printing the same id in
the same nanosecond collapse into one row on insert (`ON CONFLICT DO NOTHING`),
so the second never lands. Changing a unique constraint on a compressed
hypertable is a separate migration. The correction side can no longer amend
the wrong one of them.

## Fix

- **Contract (additive):**
  - `market.v1.TradeCorrection` and `TradeCorrectionKind`, on the new topic
    `md.trade_corrections.v1`.
  - The correction carries the replacement print, `exchange`, and its own `seq`
    (principle 5).
  - Alpaca gives an amendment no id, so `seq` is the vendor trade id the message
    is about: the replacement's id for CORRECTED, the busted print's id for
    CANCELED/ERRORED. That is the same kind of value `Trade.seq` carries.
- **Normalizer:** `decode_trade_batch` returns `corrections`. A cancel action it
  cannot classify is counted as malformed, as is an amendment with no exchange.
- **Feed handler and replay:** both produce corrections.
- **Consolidator:** migration **0004** (0003 is #146's). `corrections::apply_window`
  runs after the correction, trade and bar flushes, so arrival order does not
  matter. It:
  1. **marks** the named print (`amended_kind`); the print is kept, never deleted;
  2. inserts a correction's replacement (`replaces_seq`) only once the original
     has been found and marked, and marks any earlier replacement that a later
     correction of the same print has superseded;
  3. rebuilds the minute's bar from the unamended prints, or deletes the bar
     when none remain.
- **Is a bar backed by `md_trades`?** The old guard compared the bar against a
  running bust count, so a second correction in a later flush never matched and
  left the bar stale. Its drop variant could also delete a REST bar. Now:
  - The consolidator records `emitted_trade_count` when it writes a bar.
  - A bar is rebuilt or dropped only while `md_trades` holds exactly that many
    **delivered** prints for its minute (`replaces_seq IS NULL`, amended or not).
    Marking and replacing never change that count, so the same test holds after
    any number of corrections.
  - REST bars from `tools/backfill` have no `emitted_trade_count`, so they are
    never rebuilt and never dropped.
  - A bar whose trades have not all landed yet waits for the trade flush that
    completes it.
- Bars already published on the bus are deliberately not rewritten.

## Evidence

Inputs are **doc-derived, not golden fixtures**: no correction or cancel frame
has been captured off the wire. The shapes come from Alpaca's "Real-time Stock
Data" page and match the field set alpacahq/alpaca-trade-api-go decodes.

Real `replay` + `consolidator` binaries, throwaway Redpanda and TimescaleDB.
The capture holds three AAPL prints on exchange V:
- seq 1 at 100.00 × 10;
- seq 2 at 150.00 × 7;
- seq 3 at 101.00 × 5.

It then holds a cancel of seq 2, and a correction of seq 3 to seq 4 at 101.25 × 5.

origin/main (`62e0b84`):

```
replay: trades_produced 3            (the c/x frames vanish)
md_trades:  1 | 100.0 | 10
            2 | 150.0 | 7
            3 | 101.0 | 5
md_bars_1m: 100.0 | 150.0 | 100.0 | 101.0 | 22 | 3
```

This branch (seq | price | size | exchange | amended_kind | replaces_seq):

```
replay: trades_produced 3, corrections_produced 2
md_trades:  1 | 100.0  | 10 | V |   |
            2 | 150.0  | 7  | V | 2 |        (busted, kept)
            3 | 101.0  | 5  | V | 1 |        (corrected, kept)
            4 | 101.25 | 5  | V |   | 3      (the replacement)
md_bars_1m: 100.0 | 101.25 | 100.0 | 101.25 | 15 | 2
```

`services/consolidator/tests/corrections_it.rs` has 10 TimescaleDB tests:
- a late cancel marks the print and rebuilds the bar;
- a correction that lands before its print and its bar still applies, and
  redelivering everything changes nothing;
- **two corrections to one minute in separate flushes, then a third**, all reach
  the bar;
- **a correction replayed after the bar was rebuilt**, plus the bar redelivered,
  changes nothing;
- a second correction of one print supersedes the first replacement;
- **a REST-backfilled bar is never rebuilt or dropped**, even when the only
  stored print in its minute is busted;
- a bar is rebuilt only once all its trades are stored;
- busting a minute's only print removes a consolidator bar;
- **a cancel from exchange N for id 7 leaves exchange V's id 7 alone**, and a
  print stored with no exchange is never touched;
- a duplicated correction in one batch does not wedge the flush.

Mutations each fail the test they target:
- dropping the exchange match fails the exchange test;
- dropping the backing test from the delete fails the REST-bar test;
- dropping it from the rebuild fails the REST-bar test and the
  all-trades-stored test.

**Upgrade path:** main's consolidator created a database, and I put a row in
`md_trades` and one in `md_bars_1m` and compressed both chunks. On that
database the new migrations applied (versions 1, 2, 4) and all 10 tests passed.
The old compressed rows read back with `exchange`, `amended_kind` and
`emitted_trade_count` NULL.

sqlx 0.8.6's `Migrator::run_direct` applies any resolved version that has not
been applied yet, whatever its order (`migrate/migrator.rs:168-182`). So #146's
0003 still applies on a database that already has 0004, and the two PRs can
merge in either order.

## Not fixed here: the SDK drops the live frame first

`alpaca-rs-client` 0.4.1 models a correction as `i/p/s` + `oi/op/os/ot`, not the
documented `oi op os ci cp cs`. `MarketDataStream::next_with_raw` parses the
whole batch before returning the raw text, and a documented-shape correction
fails that parse:

```
c: Err(Error("missing field `p`", line: 1, column: 288))
x: Ok(1)
```

On the LIVE path, then, a correction currently ends the feed session, and the
rest of its batch is lost, before this code sees it. The platform half is
complete and proven through replay. The live half needs the SDK's
`StreamCorrection` fixed and released. Cancels (`x`) already parse.

## Re-review follow-up: late prints, compressed chunks, readers

- **Backing test is `delivered >= emitted_trade_count`.** The trade writer
  stores prints the aggregator refused for an already-emitted minute (a late
  print, or #155's reconnect backfill), so md_trades can hold MORE delivered
  prints than the bar was emitted from. Equality froze such a bar forever. A
  superset rebuild is the more correct bar (it folds the late print in); fewer
  still skips. A bar is dropped only when every stored print is amended, so a
  late live print keeps it.
- **Skips are visible.** Every corrected minute whose bar could not be touched
  is returned by `apply_window`, counted in
  `timescale_correction_bar_skipped_total{reason}` (`not_a_consolidator_bar`,
  `trades_not_all_stored`) and logged at warn.
- **New ITs** (13 total): a late print after emission is folded into the
  rebuild; a bar with a late live print is not dropped; a correction (mark,
  replacement, rebuild) against an already-COMPRESSED md_trades/md_bars_1m
  chunk. The partial-storage and REST-bar tests now assert the skip reason.
  Mutations: equality in the rebuild guard fails both late-print tests; no
  guard on the drop fails the REST-bar test; no skip report fails the partial
  and REST-bar tests.
- **Docs.** The module doc now says any raw md_trades reader must filter
  `amended_kind IS NULL`, and that md_trade_corrections keeps the LATEST
  amendment per print (a later correction overwrites the row).
