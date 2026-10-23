#!/usr/bin/env bash
# After the rollout: does the F-16 egress policy hold? (BACKLOG F-16)
#
# deploy/k8s/base/networkpolicy.yaml holds bot runners (and mcp-server,
# web-ui, gateway, strategy-controller, telegram-bot) to an in-cluster allow-list
# (telegram-bot's adds Telegram's two published subnets on 443). A policy
# the CNI does not enforce is silently a no-op, so this proves it: one
# short-lived curl pod carrying the bot-runner label
# (app.kubernetes.io/managed-by=strategy-controller) must
#   - reach core-api's /healthz (the allow-list works, DNS included), and
#   - FAIL to reach the Alpaca paper trading API and a public HTTPS host
#     (the deny works).
# The pod holds no credentials (no env, no service-account token) and sends
# nothing but those three GETs. strategy-controller lists Deployments, not
# pods, so it never sees this one.
#
# It waits POLICY_SETTLE_SECS (default 15) before probing. k3s's kube-router
# programs a NEW pod's policy rules a few seconds after the pod starts. The
# first run of this check (2026-10-14) probed at once: Alpaca answered 401
# from the first second, and the public host, probed last, timed out. The
# same window applies to a freshly started bot runner, and is harmless there,
# because its binary links no broker client (scripts/check_vendor_isolation.py).
#
# Exit 1 leaves the deploy red: either the allow-list blocks core-api (bots
# could not trade) or the deny does not hold (principle 2 is back to the
# dependency graph alone).
#
# Usage: check-egress-policy.sh          (from the repo root, KUBECONFIG set)
set -euo pipefail

NS=trading
IMAGE=curlimages/curl:8.10.1
POD="egress-policy-probe-${GITHUB_RUN_ID:-manual}-${GITHUB_RUN_ATTEMPT:-0}"

cleanup() { kubectl -n "$NS" delete pod "$POD" --ignore-not-found --wait=false >/dev/null 2>&1 || true; }
trap cleanup EXIT
cleanup

# Each probe prints `<name> <http_code or 000>`; curl's exit status is ignored
# so a refused connection reads as 000 rather than ending the script.
SETTLE="${POLICY_SETTLE_SECS:-15}"
SCRIPT='
sleep '"$SETTLE"'
probe() { c=$(curl -sS -o /dev/null -m 8 -w "%{http_code}" "$2" 2>/dev/null) || true; echo "$1 ${c:-000}"; }
probe core-api http://core-api:8080/healthz
probe alpaca https://paper-api.alpaca.markets/v2/clock
probe public https://www.google.com/
'
overrides="$(POD="$POD" IMAGE="$IMAGE" SCRIPT="$SCRIPT" python3 -c '
import json, os
print(json.dumps({"spec": {"automountServiceAccountToken": False, "containers": [{
    "name": os.environ["POD"], "image": os.environ["IMAGE"],
    "command": ["sh", "-c", os.environ["SCRIPT"]],
}]}}))
')"
kubectl -n "$NS" run "$POD" --restart=Never --image="$IMAGE" \
  --labels="app.kubernetes.io/managed-by=strategy-controller,capybara.io/probe=egress-policy" \
  --overrides="$overrides" >/dev/null

deadline=$(( $(date +%s) + 90 + SETTLE ))
phase=""
while :; do
  phase="$(kubectl -n "$NS" get pod "$POD" -o jsonpath='{.status.phase}' 2>/dev/null || true)"
  case "$phase" in Succeeded|Failed) break ;; esac
  [ "$(date +%s)" -lt "$deadline" ] || break
  sleep 2
done
out="$(kubectl -n "$NS" logs "$POD" 2>/dev/null || true)"
echo "$out"

code_of() { awk -v k="$1" '$1==k {print $2}' <<<"$out"; }
core="$(code_of core-api)"; alpaca="$(code_of alpaca)"; public="$(code_of public)"
fail=0
if [ "$core" != 200 ]; then
  echo "::error::a bot-runner pod could not reach core-api (got ${core:-nothing}): the F-16 allow-list blocks the order path"
  fail=1
fi
if [ -z "$alpaca" ] || [ "$alpaca" != 000 ]; then
  echo "::error::a bot-runner pod reached the Alpaca API (HTTP ${alpaca:-unknown}): the F-16 egress policy is not enforced"
  fail=1
fi
if [ -z "$public" ] || [ "$public" != 000 ]; then
  echo "::error::a bot-runner pod reached a public HTTPS host (HTTP ${public:-unknown}): the F-16 egress policy is not enforced"
  fail=1
fi
[ "$fail" = 0 ] && echo "F-16: a bot-runner pod reaches core-api (200) and neither Alpaca nor the public internet"
exit "$fail"
