# The quote cache holds the newest USD touch (#109)

**Date:** 2026-09-16 · **Issue:** #109

## Defect

The gateway writes every venue quote for an instrument to one key,
`lvc:quote:<inst>`, with a plain `SET`. core-api's `submit::quote_cache` reads
that key as the touch for its freshness and marketability gates.

- **Last write wins, even when older.** Coinbase and Kraken overwrite each
  other in arrival order, so an older quote can replace a newer one. Kraken's
  ticker only moves on a trade, so its quotes are often the older of the two.
- **Latent Binance problem.** With Binance enabled, its quotes would land in the
  same key. They are priced in USDT, not USD, and stamped with our receive time
  because Binance frames carry no vendor clock. They would always look like the
  freshest quote.

## Fix

- `lvc::set_quote` is a newer-wins write, done atomically in a Lua script.
  - It compares the decimal digits of `ts_ns`, never a Lua number: epoch
    nanoseconds are past 2^53.
  - Equal timestamps still replace.
  - An older quote is dropped, counted in `gateway_lvc_quote_older_skipped_total`,
    and not broadcast to screens either.
- `ingest::is_usd_touch` keeps Binance quotes out of the cache and off screens,
  counted in `gateway_quotes_not_a_usd_touch_total`. The crypto-mid, which folds
  USDT to USD with a rate, is unaffected.

No per-venue key was added: nothing reads one, and core-api's single read stays
as it is.

## Evidence

Real `gateway` binary on a throwaway Redpanda and Redis. Three `BTC-USD.X`
quotes were produced in this order:
1. Coinbase at T.
2. Kraken at T−1 s (older, arriving later).
3. Binance stamped T+5 s.

origin/main (`62e0b84`):

```
after coinbase T          : bid 70000.00  ts …714060787100
after kraken T-1s (older) : bid 69990.00  ts …713060787100   (older replaced newer)
after binance T+5s (USDT) : bid 70030.00  ts …719060787100   (USDT book as the USD touch)
```

This branch:

```
after coinbase T          : bid 70000.00  ts …731854726950
after kraken T-1s (older) : bid 70000.00  ts …731854726950
after binance T+5s (USDT) : bid 70000.00  ts …731854726950
```

`tests/lvc_it.rs::an_older_quote_never_replaces_a_newer_one` (Redis) fails on
origin/main with `left: ("69000.00", …100) right: ("70000.00", …200)`. The two
timestamps are 100 ns apart at 1.789e18, closer than a double can tell apart, so
the test also catches a float comparison. The unit test
`a_binance_quote_is_never_a_usd_touch` covers the Binance exclusion.
