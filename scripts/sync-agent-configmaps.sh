#!/usr/bin/env bash
# The factory's prompts and brief schedule, from the repo into the cluster.
#
# These two ConfigMaps cannot come from kustomize: a configMapGenerator may not
# reference paths outside its own root, and the real files live under
# services/agent-runner/ — which is where they must stay, because CLAUDE.md
# keeps prompts as hot-reloadable data files "never compiled in" and the
# runtime image carries only the binary.
#
# So they are applied imperatively, and for a long time that happened in
# exactly one place — bootstrap.sh, run by hand at cluster creation. Nothing
# else refreshed them: not a Tilt build, not a rollout, not `kubectl apply -k`.
# On 2026-08-16 the cluster was found running an architect.md one commit behind
# and missing a fix it had never received, with every pod healthy and cycles
# running hourly (`F-6`). "I committed the prompt and the pods rolled" said
# nothing about what the model was actually sent.
#
# This script is the single definition, called by bootstrap.sh at creation and
# by Tilt whenever either input changes.
set -euo pipefail

NS="${NAMESPACE:-trading}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROMPTS_DIR="$REPO_ROOT/services/agent-runner/prompts"
SCHEDULE_FILE="$REPO_ROOT/services/agent-runner/factory_schedule.yaml"

if ! kubectl get namespace "$NS" >/dev/null 2>&1; then
  echo "namespace '$NS' does not exist — run deploy/k3d/bootstrap.sh first" >&2
  exit 1
fi

# Read the live schedule BEFORE overwriting it. The prompts hot-reload
# (`PromptStore` re-reads them), but factory_schedule.yaml is parsed once at
# startup, so a changed schedule needs a restart or the new briefs are simply
# not run — silently, with the pod reporting 1/1 the whole time.
live_schedule="$(kubectl -n "$NS" get configmap factory-schedule \
  -o jsonpath='{.data.factory_schedule\.yaml}' 2>/dev/null || true)"

kubectl -n "$NS" create configmap agent-prompts \
  --from-file="$PROMPTS_DIR/" \
  --dry-run=client -o yaml | kubectl apply -f -
kubectl -n "$NS" create configmap factory-schedule \
  --from-file=factory_schedule.yaml="$SCHEDULE_FILE" \
  --dry-run=client -o yaml | kubectl apply -f -

if [ "$live_schedule" != "$(cat "$SCHEDULE_FILE")" ]; then
  if kubectl -n "$NS" get deploy agent-runner >/dev/null 2>&1; then
    echo "factory_schedule.yaml changed — restarting agent-runner (it is read once at startup)"
    kubectl -n "$NS" rollout restart deploy/agent-runner
  fi
fi

# Say what is now in the cluster, in the form that makes a mismatch obvious.
# This is the check that would have caught F-6, so it runs every time rather
# than living in a runbook nobody reads.
repo_hash="$(sha256sum "$PROMPTS_DIR/architect.md" | cut -c1-12)"
echo "agent-prompts + factory-schedule applied to '$NS' (architect.md ${repo_hash}…)"
if kubectl -n "$NS" get deploy agent-runner >/dev/null 2>&1; then
  echo "verify the running pod once it settles:"
  echo "  kubectl -n $NS exec deploy/agent-runner -- sha256sum /etc/agent-runner/prompts/architect.md"
fi
