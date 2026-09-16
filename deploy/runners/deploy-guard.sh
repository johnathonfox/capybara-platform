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

# decide <candidate> <deployed>
# Prints "deploy" or "skip" on the first line and the reason on the second.
# Pure apart from asking git about history, so it is testable without a cluster.
decide() {
  local candidate=$1 deployed=${2:-} full cand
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
    printf 'skip\n%s is an ancestor of the deployed %s\n' "$cand" "$full"
    return 0
  fi
  printf 'deploy\n%s is not behind the deployed %s\n' "$cand" "$full"
}

main() {
  set -euo pipefail
  local candidate=${1:?usage: deploy-guard.sh <candidate-commit-sha>}
  local image deployed verdict reason out

  image=$(kubectl -n trading get deploy core-api \
    -o jsonpath='{.spec.template.spec.containers[0].image}' 2>/dev/null || true)
  deployed=${image##*:}
  # No tag separator at all (or no image): there is no deployed commit to compare.
  [ "$deployed" = "$image" ] && deployed=""

  { read -r verdict; read -r reason; } < <(decide "$candidate" "$deployed")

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
