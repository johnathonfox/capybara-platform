# /watch/:symbol (#379): core-api's per-symbol earnings, events and news,
# which the new page reads. Read only.
# paper-run-deadline: 120
NEEDS_OPEN=0
for s in MU NVDA; do
  core GET "/watch/earnings?symbol=$s" > /dev/null
  echo "earnings $s HTTP $code rows=$(grep -o '"date":' /tmp/body | wc -l) head: $(head -c 500 /tmp/body)"
  core GET "/watch/events?limit=100&symbol=$s" > /dev/null
  echo "events $s HTTP $code n=$(grep -o '"id":' /tmp/body | wc -l)"
  core GET "/watch/news?limit=100&symbol=$s" > /dev/null
  echo "news $s HTTP $code n=$(grep -o '"headline":' /tmp/body | wc -l)"
done
core GET "/watch/earnings?symbol=bad;sym" > /dev/null
echo "earnings bad HTTP $code $(head -c 200 /tmp/body)"
core GET "/watch/fundamentals" > /dev/null
echo "fundamentals HTTP $code rows=$(grep -o '"as_of":' /tmp/body | wc -l)"
echo "RESULT failures=$failures"
