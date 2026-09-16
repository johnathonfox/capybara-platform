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
