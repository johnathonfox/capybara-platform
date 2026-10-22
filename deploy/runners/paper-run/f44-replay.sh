# paper-run-image: agent-runner
# paper-run-secrets: ANTHROPIC_API_KEY
# paper-run-deadline: 1500
# F-44, dry run: replay the committee's decision steps (research manager,
# trader, risk manager) under the LIVE prompts on six runs from 2026-10-20 on,
# and judge each idea with the gate core-api runs. After the case file ends
# on an uncached block (CASE_END), the risk manager should read the whole
# case file the manager cached and write none of it again.
#
# Earlier runs of this scenario: the candidate replay of 2026-10-21 (every
# stored run, `# paper-run-candidate: f44`) and the live-prompt replay of
# 2026-10-22 (runs since 10-14, $4) in docs/verification/.
#
# Read-only and sends nothing: `idea_replay` SELECTs from a read-only session
# and never claims, reports or writes an idea. Spend: at most $1 in total
# and $0.50 a run (the router's own per-run budget).
set -eu
echo "replayed under:"
sha256sum /etc/agent-runner/prompts/idea_committee.md /etc/agent-runner/prompts/idea_research_manager.md \
  /etc/agent-runner/prompts/idea_trader.md /etc/agent-runner/prompts/idea_risk_manager.md
start=$(date +%s)
idea_replay --prompts-dir /etc/agent-runner/prompts --since 2026-10-20 --limit 6 \
  --concurrency 6 --cap-usd 1 --run-cap-usd 0.50
echo "RESULT read-only; nothing was sent ($(( $(date +%s) - start )) s)"
