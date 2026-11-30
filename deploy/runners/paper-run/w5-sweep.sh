# W5 on the paper host (DECISIONS 45): the 30-minute sweep. Read-only,
# through core-api: the sweeps, their spend and the recommendations made.
# paper-run-deadline: 60
# paper-run-logs: agent-runner
NEEDS_OPEN=0

core GET "/watch/sweeps?limit=5"
echo "== sweeps HTTP $code"; head -c 6000 /tmp/body; echo
expect 200 "sweeps readable"
expect_body '"enabled":true' "sweep armed in core-api"
expect_body '"state":"done"' "a finished sweep"
core GET "/watch/budget"
echo "== budget HTTP $code"; head -c 800 /tmp/body; echo
core GET "/watch/recommendations?limit=5"
echo "== recommendations HTTP $code"; head -c 4000 /tmp/body; echo
# Version 2 (PR #328): the newest finished read names no SOXL figure.
core GET "/watch/sweeps?limit=1"
if grep -q '"state":"done"' /tmp/body && ! grep -q 'SOXL' /tmp/body; then pass "newest sweep reads the constituents only"; else fail "newest sweep reads the constituents only"; fi
