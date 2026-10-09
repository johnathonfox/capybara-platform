# `F-21` — overnight-gap statistics computed in-cluster on the paper host

**Date:** 2026-10-09 (01:35–01:43Z; 21:35–21:43 ET on 2026-10-08)
**Host:** `capybara-paper` (devbox overlay), images at `df860e8`
**Account:** the paper host's own Alpaca **paper** account (market data only;
no order was placed, cancelled or changed)
**Evidence:** the `deploy-devbox` job of CI run 37869748778, and
`devbox-diagnostics` runs 37871116570 (`service=gap-stats`) and 37871157021
(`service=core-api`), both dispatched from `devbox/web-ui-redesign`.

## Why

The operator, testing the redesigned UI on the paper host, saw:

> Risk checks degraded on this deployment · No instrument has current
> overnight gap statistics (computed in the last 30 days from 100+ gaps): the
> overnight-gap check answers Unknown for every equity, so bot entries over
> budget are not refused. Run tools/gap-stats.

The banner was accurate. Nothing ran `tools/gap-stats` in-cluster (`F-21`). It
would not have helped on its own either: the host's live equity tape is IEX,
and it had never been backfilled. That is far short of the ~5 months of
sessions a 100-gap sample needs.

## What ran

`94c083f` and `df860e8` added three things:
- the `gap-stats` CronJob (`deploy/k8s/base/jobs.yaml`), enabled only in the
  devbox overlay;
- `backfill --equities --resume --days 1095` as its init container;
- a deploy step that starts the first run.

**The deploy step** (`Run gap-stats once where it never has`, 01:35:11Z):

```
job.batch/gap-stats-first-run-df860e8 created
started gap-stats-first-run-df860e8
```

The deploy's arming assertion ran afterwards with the new CronJob and Job in
the namespace:
`confirmed disarmed: 17 workload(s), 19 container(s); … armed only by the
overlay: AGENT_SUBMIT_ENABLED, BROKER_STREAM_ENABLED, RECONCILE_ENABLED,
SUBMIT_ENABLED`.

**The run** (`kubectl get job`):
`gap-stats-first-run-df860e8   Complete   1/1   4m11s`. Both containers exited 0,
on the consolidator image `ghcr.io/johnathonfox/capybara-consolidator:df860e8…`.

### Backfill (init container)

Every equity started from the window's start, because nothing was stored
under SIP (`oldest_stored: None`). Every window ended at 01:19:12Z, 16 minutes
before the run, which is the SIP embargo clamp.

| instrument | bars | finished (UTC) |
|---|---|---|
| `AAPL.US` | 570,542 | 01:35:59 |
| `SPY.US` | 628,596 | 01:36:45 |
| `SOXL.US` | 712,474 | 01:37:44 |
| `SOXS.US` | 690,927 | 01:38:37 |
| `MSFT.US` | 512,234 | 01:39:16 |

Its final line:
`"message":"backfill: done","bars":3114773,…,"from":"2023-10-10T01:35:12…","to":"2026-10-09T01:35:12…"`.
About 315 pages of up to 10,000 bars took 4 minutes. There was no 429 and no 403, so the host's
account served recent-clamped SIP history.

### gap-stats

| instrument | sessions | gaps | p1 | p99 | `F-11` record (p1, 2026-09-04, k3d) |
|---|---|---|---|---|---|
| `AAPL.US` | 752 | 751 | **-3.76%** | +2.73% | 10 gaps, unusable |
| `SPY.US` | 752 | 751 | **-1.52%** | +1.55% | 10 gaps, unusable |
| `SOXL.US` | 752 | 751 | **-13.64%** | +13.94% | -13.51% |
| `SOXS.US` | 752 | 751 | **-14.38%** | +15.38% | -14.38% |
| `MSFT.US` | 752 | 751 | **-3.00%** | +3.15% | -3.00% |

`"message":"done","instruments":5` at 01:39:21Z.

SOXS and MSFT reproduce the k3d figures to the hundredth over an overlapping
window. SOXL is within 0.13 points. AAPL and SPY now have usable rows, which
they never had on k3d. Their p1 sits between the k3d spine's figure and
`F-11`'s independent daily-bar measurement (-4.48% and -2.10%).

### core-api

```
01:35:00.959Z WARN  risk dependencies degraded; risk checks fail open  degraded=["gap_stats_stale"]
01:40:00.967Z INFO  risk dependencies healthy again
```

The first line is from the new pod's boot. The second is from the first
probe after the rows were written; the probe interval is 60s. `gap_stats_stale`
is the code behind the operator's banner (`/capabilities.risk_degraded`), so
the banner clears on the next capabilities read.

## What this did not show

- **The UI itself.** The sandbox cannot reach the LAN host, and `/capabilities`
  and `/risk/overnight-gap/stats` need a session. The operator's reload is the
  check for the banner and for the gap strip counting 5 of 5.
- **A scheduled run.** The first scheduled slot is 2026-10-09 20:40 ET.
- **A refusal.** No bot limit entry over the gap budget was placed. The gate's
  behaviour with usable rows is `F-11`'s, live-verified on 2026-09-04 and
  2026-09-16. Bot market entries are still not limited (`F-22`).

## Found by this run, fixed after it

The CronJob controller does not adopt a run started with
`kubectl create job --from=cronjob/…`:
- every sync logs `Warning UnexpectedJob … Saw a job that the controller did
  not create or forgot: gap-stats-first-run-df860e8`;
- `LAST SCHEDULE` stays `<none>`;
- `.status.lastSuccessfulTime` stays empty.

The deploy step keyed on that field alone, so every deploy before the first
scheduled success would have started another run. Each would have been a
cheap ~1-day resume, but it was not what the step promised. The follow-up
commit makes the step also skip when any `app=gap-stats` Job has succeeded.
The runbook now notes the warning as expected.
