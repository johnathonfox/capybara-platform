# Every sweep recommendation (action by time) and the rules' score history, to
# choose cases for the sweep eval. Read-only: core-api GETs.
# paper-run-deadline: 120
NEEDS_OPEN=0
after=0; page=0
while [ "$page" -lt 15 ]; do
  core GET "/watch/recommendations?source=sweep&after_id=$after&limit=200" > /dev/null
  [ "$code" = 200 ] || { fail "recommendations HTTP $code"; break; }
  echo "REC_BEGIN"; gzip -9cn /tmp/body | base64 | tr -d '\n' | fold -w 4000; echo; echo "REC_END"
  last=$(tr '{' '\n' < /tmp/body | sed -n 's/^"id":\([0-9]*\),.*/\1/p;s/.*[,]"id":\([0-9]*\),.*/\1/p' | sort -n | tail -1)
  page=$((page + 1))
  if [ -z "$last" ] || [ "$last" -le "$after" ]; then break; fi
  after=$last
done
core GET '/watch/scores/history?hours=336' > /dev/null
echo "SCORES HTTP $code"; echo "SC_BEGIN"; gzip -9cn /tmp/body | base64 | tr -d '\n' | fold -w 4000; echo; echo "SC_END"
echo "RESULT read-only; nothing was sent; pages $page; failures=$failures"
[ "$failures" -eq 0 ]
