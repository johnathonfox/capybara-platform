# The overnight gap budget judges each side on its own tail (#106)

## Claim

Verified against main at 62e0b84. `tools/gap-stats` stored only the downside
tail (`p1_gap_pct`, plus p5/p50), and `risk::overnight_gap::evaluate` applied
`|p1|` to a long and a short alike; `a_short_is_judged_on_absolute_size` and
the `sign_of_quantity_is_irrelevant` proptest pinned that. A short is hurt by
an UPWARD gap, so on an instrument whose upside tail is fatter (inverse ETF,
squeeze) a short passed a budget it breaches.

## Fix

- `gap-stats` computes `p99`: the mirror of `p1`, the same nearest rank
  counted from the top of the sorted gaps.
- Consolidator migration `0003` adds `instrument_gap_stats.p99_gap_pct`
  (additive, nullable, `numeric`). `gap-stats` writes it.
- core-api loads it into `GapStat::Known { p1_pct, p99_pct: Option<_>, .. }`.
- `evaluate`: a resulting long loses `max(-p1, 0)`, a resulting short loses
  `max(p99, 0)`. The verdict's figures carry the tail they were priced on.
- A short against a row with no p99 (written before the column existed) is
  judged on `|p1|`, the pre-#106 rule, tagged `DownsideStandInForShort`, and
  core-api counts it in `overnight_gap_degraded{reason="short_priced_on_downside_tail"}`.
  Review follow-up: an earlier revision returned Unknown here, which ALLOWS
  the order -- every short would have had no gap check at all until the stats
  job was rerun by hand. A missing ROW is still Unknown.

## Evidence

Unit, red before the `evaluate` change and green after:

- `a_short_is_judged_on_the_upside_tail`: -200 x $50 against p1 -8 / p99 +20,
  $32,214 equity, 5% kill (budget $1,610.70): was within budget on $800, now
  a breach on $2,000.
- `a_long_is_judged_on_the_downside_tail` ($800, within),
  `a_tail_pointing_the_other_way_costs_nothing`,
  `a_short_on_a_row_without_p99_is_still_judged_on_the_downside_magnitude`
  (-120 x $106 on p1 -14.44 is a $1,836.77 breach; pricing the stand-in at
  zero fails it).
- Proptests: `each_side_reads_only_its_own_tail` (was failing),
  `worst_case_is_never_negative`, both-sides `a_zero_gap_never_breaches`,
  existing monotonic-in-quantity.
- `gap.rs`: `p99_is_the_worst_upward_gap_mirroring_p1`,
  `an_instrument_that_gaps_up_harder_than_down_shows_it_in_p99`.

Database, throwaway TimescaleDB (`g3-ts`):

- `cargo test -p consolidator --test migrations_it -- --ignored`: 3 passed,
  column list and `numeric` type now include `p99_gap_pct`.
- Upgrade path: seeded an old-shape row (`p99_gap_pct` NULL) plus 150
  synthetic SOXS.US sessions with 4 gaps of +20%, 5 of -8%, the rest +0.5%;
  ran `cargo run -p gap-stats`. The row became `sample_count 149,
  p1 -8.00003, p50 0.50001, p99 20.00009`.

`cargo test -p core-api -p gap-stats` green; workspace clippy `-D warnings`
and `cargo fmt --check` clean.

## Deploy note

`gap-stats` is run by hand (no CronJob). Until it is rerun after this lands,
every existing row has a NULL p99, so SHORTS on those instruments keep the old
`|p1|` check and increment `overnight_gap_degraded`. That counter going quiet
is how you know the rerun happened. Rerun `gap-stats` right after the
migration.

## Live paper — still owed

Not run: other work shares the paper account in this phase. Recipe (a refusal
places nothing):

1. Local core-api (`docs` local recipe) with its marketdata pool pointed at a
   throwaway DB holding a row for a `shortable: true` equity, e.g. `AAPL.US`,
   with `p1_gap_pct -1`, `p99_gap_pct 30`, `sample_count 500`, fresh
   `computed_at`.
2. As the bot service principal, `POST` a market SELL that leaves a short whose
   notional x 30% exceeds 5% of account equity but x 1% does not.
   Expect 422 `overnight_gap_exceeds_daily_kill`, worst case priced on 30%.
   Before this change the same request passed the gap check.
3. Set `p99_gap_pct` NULL and `p1_gap_pct -30`, repeat: expect the same 422
   priced on 30% and `overnight_gap_degraded` to increment. Leave the account
   flat.
