# `F-11` — overnight gap sizing: design

**Status:** design approved 2026-09-03, not yet built.
**Backlog:** `F-11`, filed 2026-08-21.

## The problem

A protective stop does not fire outside regular hours. It defers to the open
(`F-3`/R7). So a position carried overnight is protected at the **opening
print**, not at the stop level — and on a 3x ETF those differ by a lot, often.

Overnight gaps, `open` vs previous `close`, two years of SIP daily bars to
2026-08-20:

| Symbol | p50 | p5 | p1 | worst | nights worse than −3% |
|---|---|---|---|---|---|
| `SOXL` | +0.45% | −8.41% | −14.44% | −21.53% | **18.5%** |
| `SOXS` | −0.36% | −9.21% | −15.01% | −19.69% | **25.7%** |
| `AAPL` | −0.02% | −1.48% | −4.48% | −9.45% | 1.6% |
| `SPY` | +0.09% | −1.03% | −2.10% | −3.99% | 0.6% |

Principle #6 ("every bot position is guarded by broker-side protection") is
satisfied **in form** and weakened **in substance**. A broker-held stop exists,
which is what the principle requires and what every report checks. What no
report says is that on these instruments the stop is jumped roughly one night
in five, so the realised loss distribution has a fat tail the stop distance
does not describe.

`soxl-long-only` holds overnight, behind exactly such a stop, today.

## Decisions

`F-11` listed three candidate fixes and called all three operator calls. The
operator chose, 2026-09-03:

1. **Size to the gap.** Cap overnight exposure so the p1 gap loss sits inside
   the spec's `daily_loss_kill_pct`. Not "ban leveraged ETFs overnight" (which
   would end `soxl-long-only` and `soxs-intraday-mean-reversion`, currently the
   platform's main order-path exercise), and not gate-only (which changes
   nothing about positions already running).
2. **Refuse, never resize.** The risk engine judges orders and rejects them; it
   does not rewrite them. Silently shrinking a bot's order would put the
   platform in the business of second-guessing a spec's intent, against
   principle #1.
3. **Bots refused, operator warned.** Mirrors the `extended_hours` precedent:
   the check lives in `submit/http` on the authenticated principal, because
   "the operator asked" is a premise a bot cannot supply.
4. **Statistics from a batch job over Timescale bars**, read through a TTL
   cache. No vendor call on the order path; honours "only feed handlers and
   batch jobs touch vendors".

## Design

### 1. The data

New job `tools/gap-stats` writes `instrument_gap_stats` into the **marketdata**
database, beside the bars it derives from (marketdata is a separate instance
from trading; their sqlx migration sets collide, which is why it is not a
second database on the trading server).

```
instrument_id     text     -- registry id, e.g. SOXL.US
sample_count      int
window_start_ns   bigint
window_end_ns     bigint
p1_gap_pct        numeric  -- negative, e.g. -14.44
p5_gap_pct        numeric
p50_gap_pct       numeric
computed_at       timestamptz
```

Gap = `(session_open − prev_session_close) / prev_session_close`, over
**regular-session prints only**, using `common::session` for RTH boundaries.

That exclusion is load-bearing. `F-2`'s finding was that ~59% of a US equity's
1m bars fall outside regular hours; letting an 04:00 pre-market print stand in
for "the open" would measure a different quantity entirely and understate the
gap, because the pre-market print is itself a partial move toward the open.

`core-api` already depends on `marketdata-store` and already reads `md_bars_1m`
(`strategy_registry/backtest_gate.rs`), so the risk path reaches this table
without new database wiring.

**No `leveraged: true` registry field is added, deliberately.** `SOXL` is
caught because it *gaps*, not because it was labelled 3x. A measured statistic
needs no hand-maintenance and does not miss the next instrument nobody
remembered to label. `contracts/registry/instruments.yaml` stays identity and
shape, which is its job; a decaying empirical statistic does not belong in a
contracts file.

### 2. The check

A pure function, `core-api/src/risk/overnight_gap.rs`:

```
worst_case = |net_qty_after| × price × |p1_gap_pct|
budget     = equity × daily_loss_kill_pct
breach     = worst_case > budget
```

Evaluated on the **resulting net position**, pre-trade — not on the order in
isolation. An order that reduces exposure can never breach.

Worked example, live numbers 2026-09-03:

```
SOXL p1 gap −14.44%,  equity $32,214,  daily_loss_kill_pct 5%
  10 shares × $106 × 14.44%  =   $153  vs budget $1,610   -> pass
 120 shares × $106 × 14.44%  = $1,836  vs budget $1,610   -> REFUSE
```

**Accepted cost, stated explicitly:** this bounds intraday size too. A scalp
that would have closed before the bell was never at gap risk, but entry is the
only moment at which sizing can still change, and the platform cannot know the
future. This is a real behavioural narrowing, accepted knowingly — not a free
win. If it proves too blunt, the follow-up is a session-aware exemption for
specs that provably flatten before the close, which is a larger change and is
out of scope here.

### 3. Three states, never two

| State | Meaning | Behaviour |
|---|---|---|
| `Known(p1)` | measured, `sample_count` above a floor, window fresh | check the budget |
| `NotApplicable` | crypto — trades continuously, no overnight gap | pass, correctly and silently |
| `Unknown` | no row, too few samples, or a stale window | **pass, and say so loudly** |

`Unknown` must never render as "clean". Fail-closed would block every
unmeasured instrument, including all crypto and anything newly added.
Fail-open *silently* is the shape that has already bitten this repo twice:
SP3 finding B5, where core-api's empty `unprotected` list returned **with**
errors was printed as a green "Clean sweep"; and `F-7`, where a broker query
that hid a bracket's `held` stop leg made the sweep call a guarded position
naked. Both are the same defect — a guarantee that is real in the code, with
nothing forcing its *input* to match.

So `Unknown` carries a distinct named signal, a metrics counter, and its own
wording wherever the figure is displayed. A caller can always tell "this is
within budget" from "we could not judge it".

### 4. Enforcement

| Principal | Breach | Unknown |
|---|---|---|
| bot (service token) | `422 overnight_gap_exceeds_daily_kill`, naming both figures | allow, emit signal |
| operator (session) | `202`, ticket shows the gap risk against the budget | allow, ticket says unmeasured |

The split lives in `submit/http` on the principal, **not** in `risk::validate`
— the engine deliberately judges the order and not the caller, and
`strategy_id` is wire-settable metadata a bot could simply omit. This is the
same reasoning that placed the `extended_hours` check there (2026-08-16).

The budget figure comes from the spec's `daily_loss_kill_pct` (an `f64` on
`contracts::spec::Risk`), converted through the `f64_to_decimal` precedent in
`promotion/geometry.rs`. Money stays `Decimal` from that point on.

## Testing

- **`proptest` on the budget function.** CLAUDE.md mandates property tests on
  the risk engine specifically, as the component where a missed edge case costs
  money. Properties: a reducing order never breaches; scaling qty scales
  worst_case monotonically; a zero p1 gap never breaches; the verdict is
  independent of order side except through resulting net.
- **A golden fixture of real captured SIP daily bars**, with percentiles
  computed independently, never hand-written. Fabricated fixtures are banned
  here for cause (`docs/legacy/LESSONS.md`).
- **All three states asserted explicitly**, including that `Unknown` is not
  reported as within-budget.
- **Mutation-check the tests before believing them.** A green suite is not
  evidence; on the account panel this session, a `contains`-based assertion
  passed against the exact bug it existed to catch.
- **Live paper verification is mandatory** — this changes the order path.

## Out of scope

- The **promotion gate** (`F-11` option c) stays untouched. Judging specs on
  gap-adjusted risk is a separate change; mixing them would make this
  un-reviewable.
- **No spec or contract change.** `daily_loss_kill_pct` already exists.
- **No session-aware exemption** for intraday-only specs (see §2).

## Risks

- **The stats job is a new thing that can silently stop.** If it stops, every
  instrument decays to `Unknown` and the cap quietly stops applying to
  everything. `Unknown` being loud is what makes that survivable; a staleness
  bound on the window is what makes it visible. Both are requirements, not
  polish.
- **p1 over a two-year window is backward-looking.** It will understate a
  regime change. This buys a bounded tail, not a guaranteed one.
- **The equity figure is account-wide** (principle #9). With several strategies
  running, each one's budget check sees the whole account, so the caps do not
  compose into a portfolio-level guarantee. Stated, not solved.
