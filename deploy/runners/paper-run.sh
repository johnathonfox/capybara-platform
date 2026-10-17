#!/usr/bin/env bash
# Run paper-account scenarios against the DEPLOYED core-api, on the paper host.
#
# Why this exists: live paper verification is mandatory for order-path
# changes (CLAUDE.md), and a cloud session holds no broker keys and cannot
# reach this host. The operator approved driving the paper account through
# this runner (2026-10-12: "just go ahead and place orders and test the
# things you need to test during market hours. it's a test account
# afterall"; "Approve a host-runner job"). `.github/workflows/paper-run.yml`
# runs this on a push to the `paper-run` branch, with the scenario names from
# that commit's `deploy/runners/paper-run/RUN`.
#
# What it may do, and nothing more:
#   - refuse to start unless core-api trades on the Alpaca PAPER API (the live
#     ConfigMap's ALPACA_TRADING_REST_URL unset or exactly paper, and no
#     override in trading-secrets);
#   - per scenario, run ONE short-lived curl pod that holds BOT_SERVICE_TOKEN
#     and the Alpaca keys by secretKeyRef (no service-account token). The pod
#     sends orders only through core-api's own routes, as the service
#     principal, and only READS Alpaca (paper trading URL hard-coded below).
#     Each scenario aborts unless the account is flat first, and tears down to
#     flat after (or only its own symbols, when it sets FLAT_SCOPE because
#     bots trade the account beside it);
#   - give a scenario a vendor DATA key only when it declares one with a
#     `# paper-run-secrets: MASSIVE_API_KEY` line (#226: what the Massive
#     plan's reference endpoints return). MASSIVE_API_KEY is the only key a
#     scenario may name; it reads market data and cannot place an order;
#   - print the pod's log, core-api's log lines from the run, and the
#     `order_submissions` rows for the keys the scenario used (a read-only
#     SELECT).
# Secrets never reach argv or a log line: curl reads them from its
# environment (`--variable %NAME`, `--expand-header`), as
# deploy/runners/probe-quote-feed.sh does.
#
# Usage: paper-run.sh SCENARIO...   (from the repo root, KUBECONFIG set)
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT"
export KUBECONFIG="${KUBECONFIG:-/etc/rancher/k3s/k3s.yaml}"
NS=trading
IMAGE=curlimages/curl:8.10.1
PAPER=https://paper-api.alpaca.markets
DIR=deploy/runners/paper-run

if [ $# -eq 0 ]; then
  echo "::error::no scenario named (deploy/runners/paper-run/RUN on the pushed commit)"
  exit 1
fi
for s in "$@"; do
  if ! [[ "$s" =~ ^[a-z0-9-]+$ ]] || [ "$s" = lib ] || [ ! -f "$DIR/$s.sh" ]; then
    echo "::error::unknown scenario '$s' (one of: $(ls "$DIR" | sed -n 's/\.sh$//p' | grep -vx lib | tr '\n' ' '))"
    exit 1
  fi
done

# ---- Guard: the deployed core-api trades on the paper API -------------------
cms="$(kubectl -n "$NS" get deploy core-api -o jsonpath='{.spec.template.spec.containers[0].envFrom[*].configMapRef.name}')"
if [ -z "$cms" ]; then
  echo "::error::core-api has no ConfigMap in envFrom; cannot prove it trades on paper"
  exit 1
fi
for cm in $cms; do
  url="$(kubectl -n "$NS" get configmap "$cm" -o jsonpath='{.data.ALPACA_TRADING_REST_URL}')"
  case "${url%/}" in
    ""|"$PAPER") ;;
    *) echo "::error::ConfigMap $cm sets ALPACA_TRADING_REST_URL=$url, not the paper API; refusing"; exit 1 ;;
  esac
done
secret_keys="$(kubectl -n "$NS" get secret trading-secrets -o go-template='{{range $k, $v := .data}}{{$k}}{{"\n"}}{{end}}')"
if grep -qx ALPACA_TRADING_REST_URL <<<"$secret_keys"; then
  echo "::error::trading-secrets defines ALPACA_TRADING_REST_URL, which would override the ConfigMap; refusing"
  exit 1
fi
for k in BOT_SERVICE_TOKEN ALPACA_KEY_ID ALPACA_SECRET_KEY; do
  if ! grep -qx "$k" <<<"$secret_keys"; then
    echo "::error::trading-secrets has no $k"
    exit 1
  fi
done
# Declared vendor data keys, checked for every scenario before any runs.
secrets_of() { sed -n 's/^# paper-run-secrets: \(.*\)$/\1/p' "$DIR/$1.sh" | head -1; }
for s in "$@"; do
  for k in $(secrets_of "$s"); do
    case "$k" in
      MASSIVE_API_KEY) ;;
      *) echo "::error::scenario $s declares $k; only MASSIVE_API_KEY may be declared"; exit 1 ;;
    esac
    if ! grep -qx "$k" <<<"$secret_keys"; then
      echo "::error::trading-secrets has no $k (declared by scenario $s)"
      exit 1
    fi
  done
done
image="$(kubectl -n "$NS" get deploy core-api -o jsonpath='{.spec.template.spec.containers[0].image}')"
echo "core-api trades on $PAPER; image $image"

status=0
for s in "$@"; do
  pod="paper-run-$s-${GITHUB_RUN_ID:-manual}-${GITHUB_RUN_ATTEMPT:-0}"
  script="$(cat "$DIR/lib.sh" "$DIR/$s.sh")"
  overrides="$(POD="$pod" IMAGE="$IMAGE" PAPER="$PAPER" SCRIPT="$script" EXTRA="$(secrets_of "$s")" python3 -c '
import json, os
key = lambda name: {"name": name, "valueFrom": {"secretKeyRef": {"name": "trading-secrets", "key": name}}}
print(json.dumps({"spec": {"automountServiceAccountToken": False, "containers": [{
    "name": os.environ["POD"],
    "image": os.environ["IMAGE"],
    "command": ["sh", "-c", os.environ["SCRIPT"]],
    "env": [key("BOT_SERVICE_TOKEN"), key("ALPACA_KEY_ID"), key("ALPACA_SECRET_KEY"),
            {"name": "CORE", "value": "http://core-api:8080"},
            {"name": "TRADING", "value": os.environ["PAPER"]},
            {"name": "DATA", "value": "https://data.alpaca.markets"}]
           + [key(k) for k in os.environ["EXTRA"].split()],
}]}}))
')"
  cleanup() { kubectl -n "$NS" delete pod "$pod" --ignore-not-found --wait=false >/dev/null 2>&1 || true; }
  cleanup
  trap cleanup EXIT
  start="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "::group::scenario $s (pod $pod, from $start)"
  kubectl -n "$NS" run "$pod" --restart=Never --image="$IMAGE" --overrides="$overrides" >/dev/null
  # 420 s unless the scenario declares more with a `# paper-run-deadline: N`
  # line (F-3's missed-exit path waits out a 300 s age bound and a sweep).
  # Capped well inside the job's 30-minute timeout, so the pod's own teardown
  # always has time to run and this loop always gets to print its log.
  secs="$(sed -n 's/^# paper-run-deadline: \([0-9][0-9]*\)$/\1/p' "$DIR/$s.sh" | head -1)"
  secs="${secs:-420}"
  [ "$secs" -le 1500 ] || secs=1500
  deadline=$(( $(date +%s) + secs ))
  phase=""
  while :; do
    phase="$(kubectl -n "$NS" get pod "$pod" -o jsonpath='{.status.phase}' 2>/dev/null || true)"
    case "$phase" in Succeeded|Failed) break ;; esac
    [ "$(date +%s)" -lt "$deadline" ] || break
    sleep 2
  done
  out="$(kubectl -n "$NS" logs "$pod" 2>/dev/null || true)"
  echo "$out"
  echo "::endgroup::"

  echo "::group::core-api log since $start ($s)"
  kubectl -n "$NS" logs deploy/core-api --since-time="$start" 2>/dev/null \
    | grep -v '"reconcile sweep complete"' | tail -n 150 || true
  echo "::endgroup::"

  coids="$(grep -oE '^COID capy-[0-9a-f-]{36}$' <<<"$out" | awk '{print $2}' | sort -u || true)"
  if [ -n "$coids" ]; then
    list="$(sed "s/.*/'&'/" <<<"$coids" | paste -sd, -)"
    echo "::group::order_submissions rows for this scenario's keys ($s)"
    kubectl -n "$NS" exec deploy/postgres -- psql -U trading -d trading -At -F ' | ' \
      -c "SELECT client_order_id, status FROM order_submissions WHERE client_order_id IN ($list) ORDER BY 1" || true
    echo "::endgroup::"
  fi

  cleanup
  trap - EXIT
  if [ "$phase" != Succeeded ]; then
    echo "::error::scenario $s ended ${phase:-without finishing} (see its log above)"
    status=1
    # A scenario that aborted or was not left flat stops the run: the next
    # one would refuse anyway, and nothing should be sent on top of it.
    break
  fi
  echo "scenario $s: passed"
done
exit "$status"
