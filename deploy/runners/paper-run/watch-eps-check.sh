# Per-stock earnings history (#380): next report and EPS surprises from
# GET /watch/earnings?symbol=. Read only.
# paper-run-deadline: 120
NEEDS_OPEN=0
for s in NVDA MU AMD; do
  core GET "/watch/earnings?symbol=$s" > /dev/null
  echo "earnings $s HTTP $code dates=$(grep -o '"date":"[0-9-]*"' /tmp/body | tr '\n' ' ') surprises=$(grep -o '"fiscal_quarter":' /tmp/body | wc -l)"
  echo "  body: $(head -c 900 /tmp/body)"
done
echo "RESULT failures=$failures"
