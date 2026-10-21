# paper-run-image: agent-runner
# paper-run-secrets: ANTHROPIC_API_KEY
# paper-run-candidate: f44
# paper-run-deadline: 1500
# F-44, dry run: replay the committee's decision steps (research manager,
# trader, risk manager) on every completed stored run, under the candidate
# research manager (services/agent-runner/prompts/candidates/f44/) with the
# live trader and risk manager, and judge each idea with the gate core-api
# runs. Every 5th run is replayed under the live prompts too, to see how
# often the old manager repeats its stored answer.
#
# Read-only and sends nothing: `idea_replay` SELECTs from a read-only session
# and never claims, reports or writes an idea. Spend: at most $13 in total
# and $0.50 a run (the router's own per-run budget).
set -eu
mkdir -p /tmp/prompts
cp /etc/agent-runner/prompts/*.md /tmp/prompts/
cp /candidate/*.md /tmp/prompts/
echo "live prompts:"
sha256sum /etc/agent-runner/prompts/idea_*.md
echo "replayed under:"
sha256sum /tmp/prompts/idea_research_manager.md /tmp/prompts/idea_trader.md /tmp/prompts/idea_risk_manager.md
start=$(date +%s)
idea_replay --prompts-dir /tmp/prompts \
  --baseline-prompts-dir /etc/agent-runner/prompts --baseline-every 5 \
  --concurrency 8 --cap-usd 13 --run-cap-usd 0.50
echo "RESULT read-only; nothing was sent ($(( $(date +%s) - start )) s)"
