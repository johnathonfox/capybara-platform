# The trade-idea committee has never passed an idea: census, 2026-10-20

**Prompt:** the operator, 2026-10-20: "i haven't see the committee actually
approve any trades".
**Read:** paper-run `ideas-census`, run 39505165862 (22:03Z, read-only).
`GET /ideas?limit=500` as the service principal, `/ideas/budget`,
`/ideas/scans/latest`. No order was sent.

## Every idea the paper host has

120 ideas, from 2026-10-04 17:50Z to 2026-10-20 22:01Z: 70 from idea-scout's
morning scan (12 scan days, up to 5 a day) and 50 ad hoc (the operator's
"Analyze", 17 of them SOXL).

| Outcome | Count |
|---|---|
| `analyzed`: passed the committee and core-api's gate | **0** |
| `rejected`: research manager "no trade" | **118** |
| `failed` before the committee: WORK "only 0 daily bars", PSKY "PSKY is unknown to the broker" | 2 |

**Every committee run stopped at the same step.** The committee is analysts,
then bull/bear debate, then research manager, then trader, then risk manager,
then core-api's gate (`agent-runner/src/ideas/committee.rs`). All 118 ended at
the research manager with `decision: "no_trade"`. None reached the trader, so
the risk manager never ruled and the gate never judged an idea. The answers
parse correctly: each carries a full thesis, so this is the model's decision,
not a parse failure.

## Why the manager says no

Its prompt (`prompts/idea_research_manager.md`) lists the reasons to decline
(mixed evidence, already extended, illiquid or hard to borrow, earnings in
the window) and says: **"Most candidates should be 'no_trade'."**

What it is given, from idea-scout:
- the session's biggest movers: median one-day move 22.8%, 33 of 69 under $5;
- no direction hint on any of the 120.

Keyword tally over the 118 theses (one thesis usually gives several reasons):

| Reason named | Theses |
|---|---|
| extended / chasing / exhausted | 51 |
| poor reward to risk at the current price | 50 |
| illiquid, thin, frenzy or penny | 33 |
| not shortable (so no short side) | 32 |
| mixed evidence | 27 |
| corporate action: spin-off, split, merger offer | 16 |
| earnings in the holding window | 11 |

Examples, from the stored `status_reason`:
- **SDEV** (10-05): "ran about 740% in 20 bars … a long here chases an
  exhausted, extended move. The short case is credible but cannot be executed
  because the stock is not shortable."
- **CTVA** (10-05): "The roughly 86% drop is the Oct 1 Vylor spin-off. It is a
  mechanical repricing" (the scout ranked a spin-off as a mover, as the
  scanner did splits before F-41).
- **SLN** (10-20): "now a merger-arb instrument … pinned at 19.56–19.61 after
  Merck KGaA's $20/ADS cash offer".
- **SOXL** (ad hoc, 10-20 21:34Z): "Bull and bear both reject entry at 103.23
  … The after-hours 103.23 print is unconfirmed".

## Reading

The pipeline works as built: it reached the model, spent within its caps
($0.654 of $5 today) and recorded every reason. The empty result comes from
two choices compounding:
1. The scout hands the committee the day's most extreme movers, which are
   largely the cases the manager's prompt lists as reasons to decline.
2. The manager is told the default is no trade.

So the risk manager and core-api's deterministic gate, the stages built to
filter, have never run on a real idea.

This record changes nothing. What to change is the operator's call (BACKLOG
`F-44`).
