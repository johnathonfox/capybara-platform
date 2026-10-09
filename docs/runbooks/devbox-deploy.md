# Deploying to the devbox (`capybara-paper`)

The paper host is deployed by CI alone. Nothing is built on the host: the
`images` job pushes one image per service to GHCR tagged with the commit SHA,
and `deploy-devbox` applies the `devbox` overlay pinned to that tag.

## From `main`

Merge. Every push to `main` builds images and deploys them.

## From a branch

Push a branch whose name starts with `devbox/`:

```
git switch -c devbox/try-the-thing
git push -u origin devbox/try-the-thing
```

That builds images for the branch commit and deploys them, exactly as a `main`
push would. Ordinary feature branches do not deploy, which is the point of the
prefix — a deploy to the shared paper host should be something you asked for.

**A branch deploy wins** over whatever is running. **The next push to `main`
reclaims the host**, so a branch left deployed is corrected by the next merge
rather than sticking until someone notices.

Pull requests never deploy. This job runs on a self-hosted runner with
passwordless sudo and cluster access, and a `pull_request` trigger would execute
branch code there. Pushing a branch already requires write access to the repo,
which is why a push may do what a PR may not.

## What is running right now

```
ssh johnathon@capybara-paper.local \
  'sudo k3s kubectl -n trading get deploy -o jsonpath="{range .items[*]}{.metadata.name}={.spec.template.spec.containers[0].image}{\"\n\"}{end}"'
```

Every service's tag is the full commit SHA. Compare it with `git rev-parse main`.

## The no-rollback guard

`deploy/runners/deploy-guard.sh` runs first and can skip the deploy. It skips
only when the commit being deployed is an ancestor of the commit already
running **and** that running commit is on `main` — a genuine race between two
`main` runs, which happened on 2026-09-15 when an older run's deploy finished
39s after a newer one and left the devbox a commit behind.

Everything else deploys: the same commit again, an older deployment, a branch
commit, or a deployment whose tag it cannot identify.

**Re-running an OLD run's `deploy-devbox` job is still a rollback vector**: it
executes that commit's workflow, which may predate the guard. To repair the
host, re-run the NEWEST run, or push again.

## The equity feeds (`ALPACA_QUOTE_FEED`, `ALPACA_DATA_FEED`)

The devbox overlay puts both equity feeds on SIP, the consolidated tape
(operator decisions 2026-10-09):
- **`ALPACA_QUOTE_FEED=sip`** pins every equity latest quote. The risk check
  prices orders on it; the protective sweep, the extended-hours close and the
  ticket's quote strip read it too. All of them change together. The strip
  says which tape it shows ("SIP NBBO, broker latest quote").
- **`ALPACA_DATA_FEED=sip`** picks feed-handlers' equity trade stream. That
  stream feeds the 1m bars, bots' bars, the strip's last close and the
  overnight-gap price, now from 04:00 to 20:00 ET instead of IEX's 08:00 to
  17:00. The scanner follows it (no `SCANNER_DATA_FEED` here), and idea-scout
  already used sip.

Both live in the overlay. The deploy never reads either name from the
GitHub environment: the only GitHub variables it reads are
`DEVBOX_DEPLOY_PAUSED` and `PLAID_ENV`. A variable called `ALPACA_QUOTE_FEED`
or `ALPACA_DATA_FEED` there changes nothing. A key of either name in
`trading-secrets` would override the overlay, so the deploy refuses one.
`ALPACA_DATA_FEED` must be exactly `sip` or `iex`. core-api trims and
lowercases `ALPACA_QUOTE_FEED`.

The deploy checks both twice:
- **Before the overlay is applied** (after the credential steps have
  written their secrets): "Equity feeds are readable with this
  host's keys" (`deploy/runners/probe-quote-feed.sh`). It asks Alpaca for
  AAPL's latest quote three ways (the account default, `feed=sip`,
  `feed=iex`). It uses this host's own keys, in a one-off pod that holds only
  those two. It prints each answer, and stops the deploy unless every pinned
  feed answers with a current two-sided quote. A Basic plan answers `feed=sip`
  with 403 "subscription does not permit querying recent SIP data". For the
  stream this is necessary, not sufficient.
- **After the rollout:** "Equity trade stream accepted"
  (`deploy/runners/check-trade-stream.sh`). A refused stream never shows in
  the rollout: feed-handlers retries forever while `/feeds` says armed and
  `/readyz` stays green. So this step reads the new pod's own log. It needs
  the `/v2/sip` URL, "feed authenticated and subscribed", and no error frame.
  From 04:15 to 19:55 ET on a weekday it also needs trades produced. It turns
  the deploy red otherwise. The overlay is already applied by then.

If either step fails:
- **403 on `sip`, or the stream refused.** This account has no real-time
  SIP. Delete the two `sip` lines from
  `deploy/k8s/overlays/devbox/kustomization.yaml` and push. Equities go back
  to IEX, and the strip reads "account's default feed".
- **Anything else.** Alpaca or the probe pod failed. Re-run the job once
  Alpaca answers.

After a switch, the market-data feeds panel shows leftover `ALPACA_IEX` bar
rows with a count of 0 for up to 4 days. That is expected. SIP stores every
exchange's prints, so `md_trades` grows much faster than on IEX, and nothing
deletes old rows (BACKLOG `F-24`). Watch `df` in `devbox-diagnostics` for
the first week.

## Overnight-gap statistics (the `gap-stats` CronJob)

core-api's overnight-gap check reads `instrument_gap_stats` and counts a row
only when it was computed in the last 30 days from 100+ overnight gaps.
Without such rows the check answers Unknown for every equity, bot entries over
the gap budget are not refused, and the UI shows "Risk checks degraded"
(F-21). The devbox overlay turns on the CronJob in
`deploy/k8s/base/jobs.yaml`; every other overlay leaves it suspended.

- **What it runs**, weeknights at 20:40 ET, in one pod: `backfill --equities
  --resume --days 1095`, which writes SIP 1m bars for every registry equity
  with this host's Alpaca keys, then `gap-stats`, which writes one row per
  equity. Both binaries ship in the consolidator image.
- **The first run** is started by the deploy job (`Run gap-stats once where it
  never has`) instead of waiting for 20:40. It loads three years for five
  equities, about 350 pages at a 250ms pause plus their inserts, so expect
  minutes rather than seconds. Later runs fetch about a day each. Two runs at
  once (the deploy's and the 20:40 slot, or one started by hand) do not both
  fetch: backfill holds a Postgres advisory lock, so the second waits and then
  resumes from what the first loaded. A run started by the deploy step or by
  hand makes the CronJob controller log `UnexpectedJob … did not create or
  forgot`, and `LAST SCHEDULE` stays `<none>` until a scheduled run: both are
  expected, not a fault.
- **Its logs**: run `devbox-diagnostics` with `service=gap-stats` and
  `tail=500`. It prints the newest run's `backfill` and `gap-stats` containers
  separately. Both log JSON, one object per line; a good run has five
  `"message":"backfill: instrument complete"` lines, five
  `"message":"gap statistics written"` lines whose `"gaps"` are 100 or more,
  then `"message":"done","instruments":5`. core-api then logs
  `risk dependencies healthy again` within a minute.
- **Run it again**:
  `sudo k3s kubectl -n trading create job --from=cronjob/gap-stats gap-stats-manual-$(date +%s)`.
  `--resume` never fills holes inside the stored range.
  For that, run `backfill` once without `--resume`, which re-reads the whole
  window: `ON CONFLICT DO NOTHING` keeps every stored minute as it was.
- **Stop it**: delete the `patches:` entry for `gap-stats` in
  `deploy/k8s/overlays/devbox/kustomization.yaml` and push. The base keeps it
  suspended.
