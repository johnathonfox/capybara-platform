# Realized volatility after a session gap (#105)

## Claim

`crates/spec-engine/src/indicators.rs` `RealizedVol::update` took one stddev
over the whole return window and annualized it with the elapsed time between
the LAST two bars only. Verified against main at 62e0b84 by reading the code
and with a test: on the first 5m bar after a 17h overnight gap the output was
`21.30` against `304.27` for the same returns at steady 5m spacing, a ratio of
14.28 = sqrt(204). `VolTarget` sizing divides by this number, so a session-open
entry sized as if the instrument were ~14x calmer and clamped to
`max_position_pct`. The same happened, milder (sqrt 3), on every Monday daily
bar.

## Fix

Each return in the window keeps its elapsed time, and the stddev is annualized
at the window's (lower) median spacing, which is the bar spacing whenever
fewer than half the intervals span a gap. The gap return itself stays in the
window as one return, as before.

The indicator lives in `spec-engine`, which bot-runtime and the backtester
both run, so live and backtest move together.

## Evidence

- `realized_vol_after_a_gap_is_annualized_at_the_bar_spacing`: before, FAILED
  (`steady 304.27… vs after the gap 21.30…`); after, equal.
- `realized_vol_annualizes_known_returns` (uniform spacing) unchanged and
  green: steady-state output is identical to before.
- `cargo test -p spec-engine -p backtester -p bot-runtime -p agent-runner -p promote`
  green; workspace clippy `-D warnings` and `cargo fmt --check` clean.

No golden fixture or determinism test moved. `target_fraction` is
`min(target / realized_vol, cap)`, so the understated volatility OVERSIZED the
first entries after a gap, up to the cap. Those entries are now smaller
(correct), in both backtest and live.
