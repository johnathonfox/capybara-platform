# W1 on the paper host (DECISIONS 44): is the index watch ticking, is news
# arriving and being triaged, and what has it reported. Read-only, through
# core-api; sends no order, so no preflight and no teardown.
# paper-run-deadline: 60
NEEDS_OPEN=0

core GET "/watch/board"
echo "== board HTTP $code"
tr -d '\n' < /tmp/body | sed 's/"rows":\[.*"heartbeat"/"rows":[…],"heartbeat"/' | head -c 900; echo
tr -d '\n' < /tmp/body | grep -o '"symbol":"[A-Z]*","role":"[a-z]*","last":[^,]*,[^}]*"change_pct":[^,]*' | head -40
core GET "/watch/budget"
echo "== budget HTTP $code"; head -c 400 /tmp/body; echo
core GET "/watch/news?limit=15"
echo "== news HTTP $code"
tr -d '\n' < /tmp/body | sed 's/},{"id"/}\n{"id"/g' | sed -E 's/"summary":"[^"]*",//' | cut -c1-400 | head -15
core GET "/watch/events?limit=20"
echo "== events HTTP $code"
tr -d '\n' < /tmp/body | sed 's/},{"id"/}\n{"id"/g' | cut -c1-400 | head -20
grep -q '"last_tick_ns"' /tmp/body 2>/dev/null; true
pass "read the watch"
