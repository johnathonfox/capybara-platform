# Bot warm path: indicators only, no duplicate buckets (#84, #85, #87)

**Deployed to k3d 2026-09-16 13:48 ET**, bot-runtime
`capybara_bot-runtime:warm-1789580859@sha256:c8882993…`, set on the
`bot-runtime` image anchor and rolled by strategy-controller to all four runners
(`btc-1h-mean-reversion`, `btc-1h-zscore-mean-reversion-tight`,
`soxl-long-only`, `soxs-intraday-mean-reversion`). Account flat before the roll.

## Observed

- Every runner warmed from history through `StrategyEngine::warm` and handed the
  still-open bucket's minutes to the live roller:
  `warm-up: engine seeded from history … timeframe_bars 600, open_bucket_minutes`
  14 (BTC 1h), 4 (SOXL 15m), 3 (SOXS 5m).
- No `backlog replay` line and `bot_stale_bars_skipped_total` absent: a restarted
  consumer resumes at its committed offset, its triggering bars are fresh, and
  closed buckets go down the live path.
- `soxs-intraday-mean-reversion` 5 minutes later: `bot_bars_accepted_total 6`,
  `bot_timeframe_bars_total 1`, no position/equity read errors — a live bucket
  closed and was evaluated with the real account context.
- `bot_bars_duplicate_total` absent: a restart that resumes at its committed
  offset redelivers nothing warm-up seeded. The duplicate path (a NEW consumer
  group replaying retention) is exercised by unit tests only.

## Not observable on demand

A trade taken on the previous session's last bucket at the next open (#84), a
DCA budget after a restart (#85, no DCA strategy is active), and a phantom
track (#84) all need a signal on a specific bar. They are covered by unit tests
in `spec-engine` and `bot-runtime`, each mutation-checked against the old
behaviour.
