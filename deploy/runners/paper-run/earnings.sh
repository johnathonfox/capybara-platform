# W9 (the stocks' earnings), this morning's brief, overnight recommendations.
# Read-only.
# paper-run-deadline: 60
# paper-run-logs: index-watch telegram-bot
NEEDS_OPEN=0

core GET "/watch/earnings"
echo "== earnings HTTP $code"; head -c 4000 /tmp/body; echo
expect 200 "earnings readable"
expect_body 'upcoming_next_10_days' "an earnings section"
core GET "/watch/events?limit=50"
echo "== earnings events"; grep -o '"kind":"earnings"[^}]*' /tmp/body | head -8
core GET "/watch/morning?limit=1"
echo "== brief"; head -c 5000 /tmp/body; echo
expect_body '"state":"done"' "today's brief written"
core GET "/watch/recommendations?limit=5"
echo "== recs"; grep -o '"id":[0-9]*,"source":"[a-z]*","action":"[a-z_]*"[^}]*"issued_at_ns":[0-9]*' /tmp/body | head -5
