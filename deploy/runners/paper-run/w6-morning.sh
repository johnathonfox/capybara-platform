# W6 on the paper host (DECISIONS 45): the daily brief. Read-only, through
# core-api: the briefs, and the spend they share with triage and the sweep.
# paper-run-deadline: 60
# paper-run-logs: agent-runner
NEEDS_OPEN=0

core GET "/watch/morning?limit=3"
echo "== morning HTTP $code"; head -c 8000 /tmp/body; echo
expect 200 "briefs readable"
expect_body '"enabled":true' "brief armed in core-api"
expect_body '"state":"done"' "a written brief"
if grep -q 'SOXL [0-9$]\|SOXL at\|SOXL is' /tmp/body; then fail "no SOXL figure in the brief"; else pass "no SOXL figure in the brief"; fi
core GET "/watch/budget"
echo "== budget HTTP $code"; head -c 800 /tmp/body; echo
