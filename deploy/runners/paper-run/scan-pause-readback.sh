# The daily-scan pause (DECISIONS 26) on the paper host after it deployed,
# read-only, as the service principal: the setting reads, and reads `on`;
# its history is refused (admin only). Then today's latest scan and the
# newest ideas, to judge the first F-44 D live scan day, which ran before the
# earnings-calendar fix (F-47) deployed. Changes nothing: no setting is
# written (a write during the live gate would put a paused interval over
# today's scan ideas), and no order is sent, so no preflight and no teardown.
# paper-run-deadline: 120
NEEDS_OPEN=0
echo "now $(date -u +%FT%TZ)"
core GET /settings/idea_daily_scan
expect 200 "the service principal reads the daily-scan setting"
expect_body '"value":"on"' "the daily scan is on"
expect_body '"source":"default"' "nobody has set it"
core GET /settings/idea_daily_scan/history
expect 403 "the setting's history is refused to the service principal"
core GET /ideas/scans/latest
core GET '/ideas?limit=60' > /dev/null
echo "== ideas HTTP $code bytes $(wc -c < /tmp/body)"
echo "IDEAS_BODY_BEGIN"
cat /tmp/body; echo
echo "IDEAS_BODY_END"
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
