# #227 after hours on the paper host, read-only: the after-hours board's
# header and top 10 (last, today's close, change since it), and for its top
# three symbols Alpaca's own SIP latest trade and the trades stamped
# 20:00:00Z (the closing cross, condition 6), to recompute the change by
# hand. Then whether the regular board still answers. No order.
# paper-run-deadline: 120
NEEDS_OPEN=0
field() { echo "$1" | sed -nE "s/.*\"$2\":(\"[^\"]*\"|[^,}]*).*/\1/p" | tr -d '"'; }
echo "now $(date -u +%FT%TZ)"
core GET /scanner/afterhours > /dev/null
echo "== afterhours HTTP $code"
tr -d '\n' < /tmp/body | sed 's/"rows":\[.*//' | head -c 700; echo
tr -d '\n' < /tmp/body | sed 's/.*"rows":\[//' | sed 's/},{/}\n{/g' > /tmp/rows
n=0; prev=; ordered=1; tops=
while IFS= read -r r || [ -n "$r" ]; do
  n=$((n + 1))
  s=$(field "$r" symbol); c=$(field "$r" chg_vs_close_pct)
  [ "$n" -le 10 ] && echo "top $n $s last $(field "$r" last) close $(field "$r" session_close) chg $c gap $(field "$r" gap_pct) vol $(field "$r" window_vol)"
  [ "$n" -le 3 ] && tops="$tops $s"
  a=$(echo "$c" | tr -d '-')
  if [ -n "$prev" ] && awk -v a="$a" -v p="$prev" 'BEGIN { exit !(a > p + 0.0001) }'; then ordered=0; fi
  prev=$a
done < /tmp/rows
echo "afterhours rows $n ordered_by_abs_chg $ordered"
[ "$ordered" = 1 ] || fail "afterhours rows are not ordered by |chg_vs_close_pct|"
day=$(date -u +%F)
for s in $tops; do
  for q in "trades/latest?feed=sip" "trades?feed=sip&start=${day}T20:00:00Z&end=${day}T20:00:01Z&limit=50"; do
    code=$(curl -sS -m 30 -o /tmp/t -w '%{http_code}' \
      --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
      --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
      --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
      "$DATA/v2/stocks/$s/$q") || code=000
    echo "ALPACA $s ${q%%\?*} HTTP $code $(head -c 1500 /tmp/t)"
  done
done
core GET /scanner/regular > /dev/null
echo "== regular HTTP $code $(tr -d '\n' < /tmp/body | sed 's/"rows":\[.*//' | head -c 300)"
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
