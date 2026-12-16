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
#     plan's reference endpoints return). MASSIVE_API_KEY and SEC_USER_AGENT
#     (F-50 option B: the operator's contact string SEC EDGAR asks for; not a
#     key at all) and FINNHUB_API_KEY (2026-12-16: capturing Finnhub's
#     per-stock earnings frames) are the only ones a curl scenario may name;
#     none can place an order;
#   - print the pod's log, core-api's log lines from the run, and the
#     `order_submissions` rows for the keys the scenario used (a read-only
#     SELECT);
#   - run a scenario that declares `# paper-run-image: agent-runner` in the
#     DEPLOYED agent-runner image instead (F-44's dry-run replay, which keeps
#     every LLM call inside agent-runner). That pod gets no broker key and no
#     core-api token: only agent-runner's own ConfigMaps, PGPASSWORD, the
#     model keys it declares (ANTHROPIC_API_KEY, the only key allowed in this
#     mode), the live `agent-prompts` ConfigMap at /etc/agent-runner/prompts,
#     and, with `# paper-run-candidate: NAME`, the prompt files under
#     services/agent-runner/prompts/candidates/NAME/ at /candidate (a
#     ConfigMap made for the run and deleted after it). It runs without
#     lib.sh, and is not flat-checked: it cannot send an order;
#   - run a scenario that declares `# paper-run-image: idea-scout` in the
#     DEPLOYED idea-scout image instead (F-44 D slice 3's scan dry run,
#     `idea_scan_dryrun`). That pod gets idea-scout's ConfigMaps (the
#     Deployment's configMapRefs only, never its secretRef: that is the whole
#     of trading-secrets, BOT_SERVICE_TOKEN with it) and, by secretKeyRef,
#     exactly the four vendor DATA keys the scan reads, every one declared on
#     the scenario's one `# paper-run-secrets:` line: MASSIVE_API_KEY
#     FINNHUB_API_KEY IDEA_ALPACA_KEY_ID IDEA_ALPACA_SECRET_KEY. No core-api
#     token, no PGPASSWORD, no volume, no service-account token, no
#     `# paper-run-candidate:`, and no label but `kubectl run`'s own (an
#     `app: idea-scout` pod would join idea-scout's Service). It runs without
#     lib.sh, under requests 25m/64Mi and limits 1 CPU/512Mi, and is not
#     flat-checked: it cannot send an order.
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
image_of() { sed -n 's/^# paper-run-image: \(.*\)$/\1/p' "$DIR/$1.sh" | head -1; }
candidate_of() { sed -n 's/^# paper-run-candidate: \(.*\)$/\1/p' "$DIR/$1.sh" | head -1; }
CANDIDATES=services/agent-runner/prompts/candidates
# The idea-scout mode's keys: every one required, no other allowed.
IDEA_SCOUT_KEYS="MASSIVE_API_KEY FINNHUB_API_KEY IDEA_ALPACA_KEY_ID IDEA_ALPACA_SECRET_KEY"
for s in "$@"; do
  mode="$(image_of "$s")"
  required=""
  case "$mode" in
    "") allowed="MASSIVE_API_KEY SEC_USER_AGENT FINNHUB_API_KEY" ;;
    agent-runner) allowed=ANTHROPIC_API_KEY
      c="$(candidate_of "$s")"
      if [ -n "$c" ] && { ! [[ "$c" =~ ^[a-z0-9-]+$ ]] || [ ! -d "$CANDIDATES/$c" ]; }; then
        echo "::error::scenario $s names candidate '$c'; no directory $CANDIDATES/$c"; exit 1
      fi
      if ! grep -qx POSTGRES_PASSWORD <<<"$secret_keys"; then
        echo "::error::trading-secrets has no POSTGRES_PASSWORD (scenario $s reads the database)"; exit 1
      fi ;;
    idea-scout) allowed="$IDEA_SCOUT_KEYS" required="$IDEA_SCOUT_KEYS"
      if [ -n "$(candidate_of "$s")" ]; then
        echo "::error::scenario $s names a candidate; only agent-runner mode takes one"; exit 1
      fi
      # secrets_of reads the first line only: a second would be ignored.
      if [ "$(grep -c '^# paper-run-secrets: ' "$DIR/$s.sh")" -ne 1 ]; then
        echo "::error::scenario $s must declare its keys on exactly one '# paper-run-secrets:' line"; exit 1
      fi ;;
    *) echo "::error::scenario $s asks for image '$mode'; only agent-runner or idea-scout may be named"; exit 1 ;;
  esac
  declared="$(secrets_of "$s")"
  for k in $declared; do
    case " $allowed " in
      *" $k "*) ;;
      *) echo "::error::scenario $s declares $k; only $allowed may be declared${mode:+ in $mode mode}"; exit 1 ;;
    esac
    if ! grep -qx "$k" <<<"$secret_keys"; then
      echo "::error::trading-secrets has no $k (declared by scenario $s)"
      exit 1
    fi
  done
  # Every required key declared, and no word twice: the declared set is
  # exactly the required one.
  for k in $required; do
    case " $declared " in
      *" $k "*) ;;
      *) echo "::error::scenario $s does not declare $k; $mode mode needs exactly: $required"; exit 1 ;;
    esac
  done
  if [ -n "$required" ] && [ "$(wc -w <<<"$declared")" -ne "$(wc -w <<<"$required")" ]; then
    echo "::error::scenario $s declares '$declared'; $mode mode needs exactly: $required"; exit 1
  fi
done
image="$(kubectl -n "$NS" get deploy core-api -o jsonpath='{.spec.template.spec.containers[0].image}')"
echo "core-api trades on $PAPER; image $image"

status=0
for s in "$@"; do
  pod="paper-run-$s-${GITHUB_RUN_ID:-manual}-${GITHUB_RUN_ATTEMPT:-0}"
  cm=""
  if [ "$(image_of "$s")" = agent-runner ]; then
    run_image="$(kubectl -n "$NS" get deploy agent-runner -o jsonpath='{.spec.template.spec.containers[0].image}')"
    ar_cms="$(kubectl -n "$NS" get deploy agent-runner -o jsonpath='{.spec.template.spec.containers[0].envFrom[*].configMapRef.name}')"
    c="$(candidate_of "$s")"
    if [ -n "$c" ]; then
      cm="paper-run-candidate-$c"
      kubectl -n "$NS" create configmap "$cm" --from-file="$CANDIDATES/$c/" \
        --dry-run=client -o yaml | kubectl apply -f - >/dev/null
      echo "candidate $c: $(cd "$CANDIDATES/$c" && sha256sum -- *.md | tr '\n' ' ')"
    fi
    echo "scenario $s runs in $run_image (ConfigMaps: $ar_cms)"
    overrides="$(POD="$pod" IMAGE="$run_image" SCRIPT="$(cat "$DIR/$s.sh")" EXTRA="$(secrets_of "$s")" CMS="$ar_cms" CM="$cm" python3 -c '
import json, os
key = lambda name, as_=None: {"name": as_ or name, "valueFrom": {"secretKeyRef": {"name": "trading-secrets", "key": name}}}
mounts = [{"name": "agent-prompts", "mountPath": "/etc/agent-runner/prompts", "readOnly": True}]
volumes = [{"name": "agent-prompts", "configMap": {"name": "agent-prompts"}}]
if os.environ["CM"]:
    mounts.append({"name": "candidate", "mountPath": "/candidate", "readOnly": True})
    volumes.append({"name": "candidate", "configMap": {"name": os.environ["CM"]}})
print(json.dumps({"spec": {"automountServiceAccountToken": False, "volumes": volumes, "containers": [{
    "name": os.environ["POD"],
    "image": os.environ["IMAGE"],
    "command": ["sh", "-c", os.environ["SCRIPT"]],
    "envFrom": [{"configMapRef": {"name": n}} for n in os.environ["CMS"].split()],
    "env": [key("POSTGRES_PASSWORD", "PGPASSWORD")] + [key(k) for k in os.environ["EXTRA"].split()],
    "volumeMounts": mounts,
    "resources": {"requests": {"cpu": "25m", "memory": "32Mi"}, "limits": {"cpu": "1", "memory": "512Mi"}},
}]}}))
')"
  elif [ "$(image_of "$s")" = idea-scout ]; then
    run_image="$(kubectl -n "$NS" get deploy idea-scout -o jsonpath='{.spec.template.spec.containers[0].image}')"
    # The configMapRefs only. The Deployment's secretRef is the whole of
    # trading-secrets, BOT_SERVICE_TOKEN with it; this jsonpath leaves it out.
    is_cms="$(kubectl -n "$NS" get deploy idea-scout -o jsonpath='{.spec.template.spec.containers[0].envFrom[*].configMapRef.name}')"
    if [ -z "$run_image" ] || [ -z "$is_cms" ]; then
      echo "::error::idea-scout has no image or no ConfigMap in envFrom; refusing scenario $s"; exit 1
    fi
    echo "scenario $s runs in $run_image (ConfigMaps: $is_cms; keys: $(secrets_of "$s"))"
    overrides="$(POD="$pod" IMAGE="$run_image" SCRIPT="$(cat "$DIR/$s.sh")" EXTRA="$(secrets_of "$s")" CMS="$is_cms" python3 -c '
import json, os
key = lambda name: {"name": name, "valueFrom": {"secretKeyRef": {"name": "trading-secrets", "key": name}}}
print(json.dumps({"spec": {"automountServiceAccountToken": False, "containers": [{
    "name": os.environ["POD"],
    "image": os.environ["IMAGE"],
    "command": ["sh", "-c", os.environ["SCRIPT"]],
    "envFrom": [{"configMapRef": {"name": n}} for n in os.environ["CMS"].split()],
    "env": [key(k) for k in os.environ["EXTRA"].split()],
    "resources": {"requests": {"cpu": "25m", "memory": "64Mi"}, "limits": {"cpu": "1", "memory": "512Mi"}},
}]}}))
')"
  else
  run_image="$IMAGE"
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
  fi
  cleanup() {
    kubectl -n "$NS" delete pod "$pod" --ignore-not-found --wait=false >/dev/null 2>&1 || true
    if [ -n "$cm" ]; then kubectl -n "$NS" delete configmap "$cm" --ignore-not-found >/dev/null 2>&1 || true; fi
  }
  # A pod left by an earlier attempt; the candidate ConfigMap was just made.
  kubectl -n "$NS" delete pod "$pod" --ignore-not-found --wait=false >/dev/null 2>&1 || true
  trap cleanup EXIT
  start="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "::group::scenario $s (pod $pod, from $start)"
  kubectl -n "$NS" run "$pod" --restart=Never --image="$run_image" --overrides="$overrides" >/dev/null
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

  # A scenario may name other deployments whose recent log it needs
  # (`# paper-run-logs: agent-runner index-watch`): read-only, last 200 lines.
  for d in $(sed -n 's/^# paper-run-logs: \(.*\)$/\1/p' "$DIR/$s.sh" | head -1); do
    case "$d" in *[!a-z-]*) continue ;; esac
    echo "::group::$d log ($s)"
    kubectl -n "$NS" logs "deploy/$d" --tail=200 2>/dev/null | cut -c1-400 || true
    echo "::endgroup::"
  done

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
