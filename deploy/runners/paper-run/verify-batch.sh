# The held-back checks for tonight's batch (#331-#336). Read-only.
# paper-run-deadline: 60
# paper-run-logs: telegram-bot core-api
NEEDS_OPEN=0

core GET "/watch/recommendations?limit=5"
echo "== recs HTTP $code"; head -c 5000 /tmp/body; echo
expect 200 "recommendations readable"
expect_body 'composite_return_pct' "a recommendation graded on the composite (W4)"
core GET "/watch/recommendations?after_id=1&limit=3"
expect 200 "the after_id cursor (W7)"
core GET "/watch/flows"
expect_body 'INDEX STOCKS' "the stocks' short-sale line"
core GET "/watch/sweeps?limit=1"
echo "== sweep"; head -c 2500 /tmp/body; echo
expect_body '"state":"done"' "the latest sweep finished"
