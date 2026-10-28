# DECISIONS 27 on the paper host (deployed 2026-10-28 16:43Z, 9655ed1):
# SOFI reported 10-27 before the open, so an Analyze after the deploy should
# carry `earnings_reported_days_ago`, the report's surprise and Massive's
# label counts since it, and the gate flag `EarningsReported` in place of
# `EarningsUnknown`. Reads SOFI's newest ideas, each with its detail (facts,
# `last_earnings`, gate, runs). Read-only, as the service principal: the
# Analyze itself is the operator's click; no order, no setting.
# paper-run-deadline: 120
NEEDS_OPEN=0
echo "now $(date -u +%FT%TZ)"
core GET '/ideas?limit=200' > /dev/null
echo "== ideas HTTP $code bytes $(wc -c < /tmp/body)"
# core-api's JSON keys come sorted, so an idea's id and symbol are not
# adjacent: take the newest ideas' ids and keep those whose detail is SOFI's.
ids=$(grep -o '"id":"idea_[0-9a-f]*"' /tmp/body | cut -d'"' -f4 | head -8)
for id in $ids; do
  core GET "/ideas/$id" > /dev/null
  grep -q '"symbol":"SOFI"' /tmp/body || continue
  echo "DETAIL_BEGIN $id HTTP $code"
  cat /tmp/body; echo
  echo "DETAIL_END $id"
done
echo "RESULT read-only; nothing was sent"
exit 0
