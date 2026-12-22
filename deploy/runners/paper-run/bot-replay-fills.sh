# The rest of bot-replay-data's activity (its one page of 100 ended
# 2026-10-14): fills and splits since 10-15, every page. Read-only.
# paper-run-deadline: 120
NEEDS_OPEN=0
page=0; token=""
while :; do
  broker "/v2/account/activities?activity_types=FILL,SPLIT&after=2026-10-14T19:00:00Z&page_size=100&direction=asc${token:+&page_token=$token}"
  if [ "$code" != 200 ]; then fail "activity page $page (HTTP $code)"; break; fi
  page=$((page + 1))
  echo "ACT_BEGIN"; cat /tmp/body; echo; echo "ACT_END"
  n=$(grep -o '"activity_type"' /tmp/body | wc -l)
  if [ "$n" -lt 100 ] || [ "$page" -ge 15 ]; then break; fi
  token=$(tr '{' '\n' < /tmp/body | sed -n 's/.*"id":"\([^"]*\)".*/\1/p' | tail -1)
  sleep 0.4
done
echo "ACT pages $page"
echo "RESULT read-only; nothing was sent; failures=$failures"
[ "$failures" -eq 0 ]
