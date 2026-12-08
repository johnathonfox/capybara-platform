# Pre-market 2026-12-08 on 51e05f7: the default board and every spec board.
# Read only: core-api GETs.
# paper-run-deadline: 120
# paper-run-logs: scanner
# The boards run to hundreds of KB on one line; lib's `core` prints the
# body, which the job log cannot carry. Read them quietly instead.
qcore() {
  code=$(curl -sS -m 90 -o /tmp/body -w '%{http_code}' \
    --variable %BOT_SERVICE_TOKEN \
    --expand-header 'Authorization: Bearer {{BOT_SERVICE_TOKEN}}' \
    "$CORE$1") || code=000
  echo "-- core GET $1 HTTP $code bytes=$(wc -c < /tmp/body)"
}
qcore "/scanner/premarket"
expect 200 "default board"
echo "== DEFAULT $(grep -o '"ranked":[0-9]*' /tmp/body) $(grep -o '"scanned":[0-9]*' /tmp/body) $(grep -o '"halts_read_at_ns":[0-9a-z]*' /tmp/body) $(grep -o '"halted_now":[0-9a-z]*' /tmp/body) $(grep -o '"facts_as_of":"[^"]*"' /tmp/body)"
echo "== DEFAULT fields: cap=$(grep -o '"cap_tier":"[a-z]*"' /tmp/body | wc -l) sector=$(grep -o '"sector":"[^"]*"' /tmp/body | wc -l) dvol=$(grep -o '"dollar_vol":"[0-9]*"' /tmp/body | wc -l) halt=$(grep -o '"halt":{' /tmp/body | wc -l)"
echo "== DEFAULT halts: $(grep -o '"symbol":"[A-Z.]*"[^{}]*"halt":{[^}]*}' /tmp/body | sed 's/"last.*"halt"/ halt/' | head -5 | tr '\n' ' ')"
echo "== FACTS $(grep -o '"facts_as_of":[^,]*' /tmp/body) $(grep -o '"facts":[^,]*' /tmp/body | head -1) adv20=$(grep -o '"adv20":"[0-9.]*"' /tmp/body | wc -l) vxa=$(grep -o '"vol_x_adv20":"[0-9.]*"' /tmp/body | wc -l)"
for s in top-movers gappers-up gappers-down volume-surge big-caps-moving halted; do
  qcore "/scanner/premarket/$s"
  expect 200 "spec $s"
  echo "== SPEC $s $(grep -o '"matched":[0-9]*,"unmeasured":[0-9]*,"volume_read_for":[0-9]*' /tmp/body) rows=$(grep -o '"symbol":' /tmp/body | wc -l)"
  if [ "$s" = big-caps-moving ]; then
    echo "== BIG tiers: $(grep -o '"cap_tier":"[a-z]*"' /tmp/body | sort | uniq -c | tr '\n' ' ')"
    echo "== BIG gaps: $(grep -o '"gap_pct":"-\{0,1\}[0-9.]*"' /tmp/body | head -8 | tr '\n' ' ')"
    echo "== BIG sample: $(grep -o '"symbol":"[A-Z.]*"' /tmp/body | head -8 | tr '\n' ' ')"
  fi
  if [ "$s" = halted ]; then
    echo "== HALTED sample: $(grep -o '"symbol":"[A-Z.]*"' /tmp/body | head -8 | tr '\n' ' ') states: $(grep -o '"state":"[a-z]*"' /tmp/body | sort | uniq -c | tr '\n' ' ')"
  fi
done
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
