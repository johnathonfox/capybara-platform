# Reported earnings on the paper host, 2026-10-28: SOFI's issued report reads as a past catalyst

**What deployed:** #304 (DECISIONS 27) merged at 16:30Z and deployed at
16:43Z as `9655ed1`. deploy-devbox succeeded: rollout done, arming as the
overlay says.

**The check:**
- **The operator's Analyze:** the operator ran Analyze on SOFI from
  `/ideas` (operator request: "analyze SOFI once it's deployed").
  - Idea `idea_451ad733c8d84add999745b6075a0335`, created 16:59:03Z.
  - Context gathered 16:59:27Z; decided 17:00:43Z.
  - Committee run 159 cost $0.0947.
- **The read-back:** paper-run `sofi-reported`, run 40732207360,
  17:04Z.
- **Read-only:** `GET /ideas` and `GET /ideas/{id}` as the service principal.
  No order, no setting.

SOFI reported Q3 on 2026-10-27, before the open. That day's two ideas
(`idea_d1a904b7…` at 14:33Z, `idea_2355c85f…` at 23:11Z) both carry
`EarningsWithinHorizon { days: 0 }`: the report was treated as upcoming all
day. The second is the operator's submitted bracket.

## What the new idea carries

| | Before (`idea_2355c85f…`, 10-27 23:12Z) | After (`idea_451ad733…`, 10-28 16:59Z) |
|---|---|---|
| `earnings_in_days` | 0 | null |
| `earnings_reported_days_ago` | (none) | **1** |
| Gate flags | `EarningsWithinHorizon { days: 0 }` | **`EarningsReported { days_ago: 1 }`**, no `EarningsUnknown` |
| Gate verdict | Pass | Pass |
| Source status | 6 sources `ok` | the same plus **`report_news: ok`** |

`last_earnings`, as core-api serves it:
- event 2026-10-27, `before_open`, Q3 FY2026;
- EPS 0.18 against 0.1701 estimated: **+5.8%** surprise;
- revenue 1,371,120,000 against 1,280,811,368 estimated: **+7.1%** surprise;
- news since the report: **4 articles, 3 positive, 1 neutral, 0 negative,
  0 unlabeled** (Massive's labels for SOFI).

## What the committee did with it

- **Rating BUY, long:** entry 16.60, stop 16.10, target 17.90.
- **core-api's gate:** Pass.
- **agent-runner's own gate:** Pass.
- **The rationale opens:** "SOFI beat Q3 consensus by 5.8% on EPS and 7.1% on
  revenue", and it reads "post-earnings news flow is mostly positive".
  - Those two surprise figures exist only in the brief's new "Last earnings"
    line, which idea-scout computes; the calendar row has the actuals and
    estimates, not the percentages.
  - So the line reached the committee.
  - The prompt text itself is not served by these routes.

## Not checked here

- **The idea page in the browser:** "Last earnings (already out)" and the
  flag's wording. These are read from the same `last_earnings` and gate
  report shown above; the rendering is unit-tested in web-ui.
- **The scan's blackout on a live morning scan:** the daily scan is paused
  (DECISIONS 26). It is covered by the swing and movers flow tests.
