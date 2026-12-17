# #381: the board's day rolls at 20:00 ET. SOXL's and the composite's
# change and prior close, and the board's market. Read only.
# paper-run-deadline: 120
NEEDS_OPEN=0
core GET "/watch/board" > /dev/null
echo "board HTTP $code"
grep -o '"session_phase":"[a-z_]*"' /tmp/body
grep -o '"market":{[^}]*}' /tmp/body | head -c 300; echo
for s in SOXL INDEX NVDA TER MU; do
  grep -o "{[^{}]*\"symbol\":\"$s\"[^{}]*}" /tmp/body | grep -o '"\(symbol\|last\|prev_close\|change_pct\|change_5d_pct\|atr_pct\|role\)":[^,]*' | tr '\n' ' '; echo
done
echo "RESULT failures=$failures"
