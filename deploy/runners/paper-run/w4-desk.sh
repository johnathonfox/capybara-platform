# W4 on the paper host (DECISIONS 45): the desk's scores ticking, its
# recommendations and their grades. Read-only, through core-api.
# paper-run-deadline: 60
# paper-run-logs: index-watch
NEEDS_OPEN=0

core GET "/watch/scores/latest"
echo "== scores HTTP $code"; head -c 3500 /tmp/body; echo
core GET "/watch/scores/history?hours=2"
echo "== history HTTP $code"; tr -d '\n' < /tmp/body | sed 's/},{/}\n{/g' | tail -5
core GET "/watch/recommendations?limit=10"
echo "== recommendations HTTP $code"; head -c 4000 /tmp/body; echo
core GET "/watch/recommendations/record"
echo "== record HTTP $code"; head -c 1500 /tmp/body; echo
pass "read the desk"
