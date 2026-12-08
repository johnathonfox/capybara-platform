#!/usr/bin/env bash
# Refuse to roll the devbox BACKWARDS.
#
# Measured 2026-09-15: #71 and #72 merged a minute apart, and #71's
# `deploy-devbox` finished 39s AFTER #72's -- so all ten services on the devbox
# ran the older commit while every CI check was green. Two runs of the same
# workflow race, and the one whose images finish last wins. A concurrency group
# does not fix that on its own: it orders deploys by when they become READY,
# which is not commit order.
#
# So before any mutating step, this reads which commit the cluster already runs
# and skips the deploy only when this run's commit is a strict ANCESTOR of it --
# a provable rollback. Everything else deploys:
#   - the same commit (a deliberate re-run),
#   - an older deployment (the normal case),
#   - nothing deployed, a tag that is not a SHA, or a SHA this checkout does not
#     know. Those cannot be PROVEN to be newer, and refusing them would strand a
#     host on a stale build with no way forward but a manual apply.
#
# The deployed commit is core-api's image tag, which `deploy-devbox.sh` pins to
# the commit SHA for every service.
#
# Usage: deploy-guard.sh <candidate-commit-sha>
# Writes `deploy=true|false` to $GITHUB_OUTPUT (stdout when unset).

# decide <candidate> <deployed> [mainline-ref]
# Prints "deploy" or "skip" on the first line and the reason on the second.
# Pure apart from asking git about history, so it is testable without a cluster.
decide() {
  local candidate=$1 deployed=${2:-} mainline=${3:-${MAIN_REF:-origin/main}} full cand
  if [ -z "$deployed" ]; then
    printf 'deploy\nnothing is deployed yet\n'
    return 0
  fi
  if ! [[ "$deployed" =~ ^[0-9a-f]{7,40}$ ]]; then
    printf 'deploy\ndeployed tag %s is not a commit SHA\n' "$deployed"
    return 0
  fi
  if ! full=$(git rev-parse --verify --quiet "${deployed}^{commit}"); then
    printf 'deploy\ndeployed commit %s is unknown to this checkout\n' "$deployed"
    return 0
  fi
  cand=$(git rev-parse --verify "${candidate}^{commit}")
  if [ "$full" = "$cand" ]; then
    printf 'deploy\nre-deploying the commit that is already running\n'
    return 0
  fi
  if git merge-base --is-ancestor "$cand" "$full"; then
    # Behind what is running -- but only a rollback ALONG MAIN is a race to
    # refuse. When a `devbox/**` branch deploy put a commit here that main does
    # not contain, a main push must be able to reclaim the host, and main's tip
    # is usually an ancestor of that branch commit. Refusing there would strand
    # the devbox on an abandoned branch with no way back but a manual apply.
    if git merge-base --is-ancestor "$full" "$mainline" 2>/dev/null; then
      printf 'skip\n%s is an ancestor of the deployed %s, which is on %s\n' "$cand" "$full" "$mainline"
      return 0
    fi
    printf 'deploy\ndeployed %s is not on %s (a branch deploy); reclaiming the host\n' "$full" "$mainline"
    return 0
  fi
  printf 'deploy\n%s is not behind the deployed %s\n' "$cand" "$full"
}

main() {
  set -euo pipefail
  local candidate=${1:?usage: deploy-guard.sh <candidate-commit-sha>}
  local image deployed verdict reason out mainline

  # The mainline ref the rollback rule is judged against: main's tip AS IT
  # STANDS NOW, fetched fresh. Not the checkout's `origin/main`: on a push run
  # actions/checkout points that ref at THIS run's commit, so a newer main
  # commit already deployed read as "not on main" (a branch deploy) and the
  # older run reclaimed the host. Measured 2026-12-08: #364's run (bf1928b)
  # deployed after #366's (da46a58) and rolled the devbox back. Fall back to
  # the checkout's ref only if the fetch fails, and say so.
  if [ -z "${MAIN_REF:-}" ] && git fetch --quiet --no-tags origin \
    +refs/heads/main:refs/remotes/origin/guard-main 2>/dev/null; then
    mainline=origin/guard-main
  else
    mainline=${MAIN_REF:-origin/main}
    [ -z "${MAIN_REF:-}" ] && echo "::warning::deploy guard could not fetch main; judging against the checkout's $mainline"
  fi
  git rev-parse --verify --quiet "${mainline}^{commit}" >/dev/null || mainline=main

  image=$(kubectl -n trading get deploy core-api \
    -o jsonpath='{.spec.template.spec.containers[0].image}' 2>/dev/null || true)
  deployed=${image##*:}
  # No tag separator at all (or no image): there is no deployed commit to compare.
  [ "$deployed" = "$image" ] && deployed=""

  { read -r verdict; read -r reason; } < <(decide "$candidate" "$deployed" "$mainline")

  echo "deployed core-api image: ${image:-<none>}"
  echo "candidate commit:        $candidate"
  echo "decision:                $verdict ($reason)"

  if [ "$verdict" = skip ]; then
    echo "::notice::devbox deploy skipped: $reason. A newer commit is already running."
    out=false
  else
    out=true
  fi
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    echo "deploy=$out" >>"$GITHUB_OUTPUT"
  else
    echo "deploy=$out"
  fi
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
