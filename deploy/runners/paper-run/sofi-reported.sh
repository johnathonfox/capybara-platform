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
echo "head: $(head -c 400 /tmp/body)"
echo "SOFI mentions: $(grep -o 'SOFI[^,]\{0,40\}' /tmp/body | head -5 | tr '\n' '|')"
# An idea row serializes `id` then `symbol` (core-api's IdeaRow order).
ids=$(grep -o '"id":"idea_[0-9a-f]*","symbol":"SOFI"' /tmp/body \
  | cut -d'"' -f4 | head -3)
[ -n "$ids" ] || echo "no SOFI idea in the newest 200"
for id in $ids; do
  core GET "/ideas/$id" > /dev/null
  echo "DETAIL_BEGIN $id HTTP $code"
  cat /tmp/body; echo
  echo "DETAIL_END $id"
done
echo "RESULT read-only; nothing was sent"
exit 0
