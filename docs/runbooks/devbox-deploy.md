# Deploying to the devbox (`capybara-paper`)

The paper host is deployed by CI alone. One image per service is pushed to
GHCR tagged with the commit SHA, and `deploy-devbox` applies the `devbox`
overlay pinned to that tag. The images come from the `images` job on GitHub's
runners, or, when the repo variable `IMAGE_BUILDER` is `paper-host` (as it is
now), from `images-host` on this host's own runner with warm cargo caches (see
"Images built on the host" below).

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

## Images built on the host (`IMAGE_BUILDER=paper-host`)

`images-host` builds with `deploy/build/Dockerfile.services` and
`deploy/build/Dockerfile.web-ui`, whose cargo registry and target dirs are
persistent build-cache mounts on this host. That is what makes a build take
seconds instead of minutes, and it is also the failure mode: a build killed
partway through a step (the runner lost, the host short of memory) can leave
a target mount that the next build cannot use.

Seen on 2026-10-11: the host was rebooted for OS patches at about 20:22Z,
two minutes into run 38171703239's "Build web-ui". The job ended mid-step
with no log uploaded, and the next run's `dx bundle` crashed at once with
exit 139 and no output (run 38174484645). The service images, on their own
mounts, kept building.

So before rebooting the host, check for an `images-host` or `deploy-devbox`
job in progress (the Actions tab, or
`gh run list --branch devbox/web-ui-redesign --status in_progress`) and let
it finish. A job cut off by a reboot shows a step left "in progress" and no
uploaded log; if that happened during a build, expect the next build on
that cache to fail, and use the remedy below.

Remedy: give the step a fresh mount by bumping the generation in its cache
id (`capybara-target-web-ui-2` and so on, in the Dockerfile) and push. The
first build on it is cold (web-ui: about 10-15 min). The old mount is now
orphaned disk on the host; reclaim it with the builder's own prune (the host
builds with rootless podman, whose `buildah prune` clears build-cache mounts,
all of them, so every image's next build is cold; check with
`buildah prune --help` first), and compare `df -h /` before and after. To take
the host out of the build path entirely, unset `IMAGE_BUILDER` (the `images`
job builds on GitHub's runners, about 18 min, with no load on this host).

## Disk and market-data retention (BACKLOG `F-24`)

The paper host is also the CI runner and the image builder, and Postgres
writes to the same disk. A full disk stops Postgres, and the order path's
ledger with it.

- **The deploy refuses to start** with under 5 GB free on `/` (step "Disk has
  room" in `deploy-devbox`), and warns under 15 GB. To free space: the
  `buildah prune` described above, then old cargo caches.
- **Raw market data is bounded.** The consolidator applies a retention policy
  to `md_trades`, `md_quotes` and `md_crypto_mid` on every start, from
  `MD_RETENTION_*_DAYS` (base ConfigMap: 30). Its log shows one
  `"market-data retention"` line per table. Bars (`md_bars_1m`) are never
  dropped: the promotion gate, the factory and gap-stats read 1095 days of
  them.
- **To see sizes and policies,** run `devbox-diagnostics`. Its summary has a
  group "market-data hypertables and their policies (F-24)": each
  hypertable's size, and its retention and compression jobs with their last
  run status.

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

## Missing secret keys stop the deploy

After the credentials steps write the `capybara-paper` environment's secrets
into the cluster, and before anything is applied, "Every armed workload's
secret keys are present" (`scripts/check_required_secrets.py`) fails the
deploy if a workload the devbox overlay runs needs a key the host lacks. It
prints each armed workload's keys, then one error line per missing key:

    ::error::armed workload lacks a secret key -- CronJob/universe-facts: trading-secrets/SEC_USER_AGENT

A workload needs:
- every non-optional `secretKeyRef` in its pod spec; and
- the keys its manifest declares in the annotation
  `capybara/requires-secret-keys` (`secret/KEY` words). `envFrom` mounts a
  whole Secret, so only the job can say which keys its binary refuses to run
  without. CI (`--lint`) refuses an armed CronJob that mounts a Secret and
  declares nothing.

Keys gated by a ConfigMap flag (core-api's broker keys under
`SUBMIT_ENABLED`, idea-scout's under `IDEA_SCOUT_ENABLED`, bank-sync's,
telegram-bot's) are checked by the credentials steps, which know the flags.

To clear it: add the key under GitHub → Settings → Environments →
`capybara-paper` → Environment secrets and re-run the newest run, or disarm
the workload in the overlay. Only key names are read; no value leaves the
cluster.

## The equity feeds (`ALPACA_QUOTE_FEED`, `ALPACA_DATA_FEED`)

Two settings pick an equity tape. On the paper host:
- **`ALPACA_QUOTE_FEED=sip`** (operator decision 2026-10-09). It pins every
  equity latest quote. The risk check prices orders on it; the protective
  sweep, the extended-hours close and the ticket's quote strip read it too.
  All of them change together. The strip says which tape it shows ("SIP NBBO,
  broker latest quote").
  - To move quotes to IEX, set it to `iex`.
  - Deleting it does not mean IEX. Unset, Alpaca answers on the account's
    default tape, which is SIP for an entitled account, and the strip says
    only "account's default feed".
  - If Alpaca later refuses the pinned feed, core-api re-asks once with no
    feed and uses the account default's quote, so risk keeps a quote. The
    strip says "(SIP refused)", the read is counted in
    `equity_quote_feed_refused_total`, and an amber "Risk checks degraded"
    line shows until 30 minutes after the last refused read.
- **`ALPACA_DATA_FEED=sip`** since 2026-10-14, so feed-handlers' equity
  trade stream (bars, bots' bars, the strip's last close) is SIP. It was
  IEX while BACKLOG `F-25` was open (operator, 2026-10-09: "quotes only for
  now"): live SIP bars folded prints Alpaca's own bars exclude, a rolling
  deploy double-counted a few seconds of prints, and `backfill --resume`
  anchored on live rows. All three are fixed. The deploy's last step
  (`deploy/runners/check-trade-stream.sh`) turns red if Alpaca refuses the
  SIP stream; the fix is deleting the line (unset means IEX). The scanner,
  armed here since 2026-10-17, does not follow it: it reads its own
  `SCANNER_DATA_FEED=sip`. idea-scout already uses sip.

Both live in the overlay. The deploy never reads either name from the
GitHub environment: the only GitHub variables it reads are
`DEVBOX_DEPLOY_PAUSED` and `PLAID_ENV`. A variable called `ALPACA_QUOTE_FEED`
or `ALPACA_DATA_FEED` there changes nothing. A key of either name in
`trading-secrets` would override the overlay, so the deploy refuses one.
`ALPACA_DATA_FEED` must be exactly `sip` or `iex`; core-api trims and
lowercases `ALPACA_QUOTE_FEED`.

The deploy checks them twice:
- **Before the overlay is applied** (after the credential steps have
  written their secrets): "Equity feeds are readable with this host's keys"
  (`deploy/runners/probe-quote-feed.sh`).
  - It asks Alpaca for AAPL's latest quote three ways (the account default,
    `feed=sip`, `feed=iex`), and asks Alpaca's calendar for today's session.
    It runs a one-off pod that holds only this host's two keys, and the keys
    never appear on a command line.
  - It prints each answer, and stops the deploy unless every named feed
    answers with a two-sided quote that, while that tape is quoting today,
    is at most 15 minutes old.
  - It also asks for AAPL's split-adjusted daily bars on the pinned quote
    feed: the read core-api makes for the ticket's suggested bracket levels.
    That answer is printed, never judged. A refusal is a warning, because it
    costs the ticket its suggestion, not the deploy.
  - On a holiday, or when the calendar does not answer, the age is not
    judged.
  - A Basic plan answers `feed=sip` with 403 "subscription does not permit
    querying recent SIP data".
- **After the rollout**, for a SIP trade stream only: "Equity trade stream
  accepted" (`deploy/runners/check-trade-stream.sh`). A refused stream never
  shows in the rollout, because feed-handlers retries forever while `/feeds`
  says armed and `/readyz` stays green. So this step reads the new pod's own
  log for the SIP stream's lines: the `/v2/sip` URL, "feed authenticated and
  subscribed", and no error frame. During today's extended session it also
  needs trades produced. It does nothing while the stream is IEX.

If the probe fails:
- **403, or a delayed quote, on `sip`.** This account has no real-time SIP.
  Set `ALPACA_QUOTE_FEED=iex` in `deploy/k8s/overlays/devbox/kustomization.yaml`.
- **401.** Alpaca did not accept this host's keys. Fix `ALPACA_KEY_ID` /
  `ALPACA_SECRET_KEY` in the `capybara-paper` environment; the feed setting
  is not the cause.
- **Anything else** (a 5xx, no answer, the pod did not finish). Alpaca or
  the probe failed, and nothing was applied. Re-run the job once Alpaca
  answers.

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
