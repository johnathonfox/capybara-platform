# paper-run-image: agent-runner
# paper-run-secrets: ANTHROPIC_API_KEY
# paper-run-deadline: 1500
# F-44, dry run: replay the committee's decision steps (research manager,
# trader, risk manager) under the LIVE prompts on the completed runs since
# 2026-10-14, and judge each idea with the gate core-api runs. After the
# research manager went live with prompt caching (2026-10-22), it checks
# that the new layout decides as the replayed candidate did and that the
# risk manager reads the case file from the cache.
#
# The candidate replay of 2026-10-21 used `# paper-run-candidate: f44` and
# every stored run (docs/verification/2026-10-21-f44-replay.md).
#
# Read-only and sends nothing: `idea_replay` SELECTs from a read-only session
# and never claims, reports or writes an idea. Spend: at most $4 in total
# and $0.50 a run (the router's own per-run budget).
set -eu
echo "replayed under:"
sha256sum /etc/agent-runner/prompts/idea_committee.md /etc/agent-runner/prompts/idea_research_manager.md \
  /etc/agent-runner/prompts/idea_trader.md /etc/agent-runner/prompts/idea_risk_manager.md
start=$(date +%s)
idea_replay --prompts-dir /etc/agent-runner/prompts --since 2026-10-14 \
  --concurrency 8 --cap-usd 4 --run-cap-usd 0.50
echo "RESULT read-only; nothing was sent ($(( $(date +%s) - start )) s)"
