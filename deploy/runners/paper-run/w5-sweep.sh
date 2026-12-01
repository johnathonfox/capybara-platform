# W5 on the paper host (DECISIONS 45): the 30-minute sweep. Read-only,
# through core-api. After #330: the newest reads name nothing about SOXL.
# paper-run-deadline: 60
# paper-run-logs: agent-runner
NEEDS_OPEN=0

core GET "/watch/sweeps?limit=3"
echo "== sweeps HTTP $code"; head -c 8000 /tmp/body; echo
expect 200 "sweeps readable"
expect_body '"state":"done"' "a finished sweep"
if grep -qi 'soxl' /tmp/body; then fail "no mention of SOXL in the last three sweeps"; else pass "no mention of SOXL in the last three sweeps"; fi
