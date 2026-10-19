# The scanner's published boards, read-only, through core-api (#225, #227,
# #231). Prints each window's header fields and its top 50 rows (move, last,
# previous close, window volume, adv20, vol_x_adv20), and fails on any
# top-50 symbol the non-equity rule should have left out (a five-letter
# symbol ending W, U or R, or a dotted warrant, unit or right class).
# Sends no order, so it needs no flat account: no preflight, and it ends
# without the teardown `finish` would run.
# paper-run-deadline: 120
NEEDS_OPEN=0

field() { echo "$1" | sed -nE "s/.*\"$2\":(\"[^\"]*\"|[^,}]*).*/\1/p"; }

for w in premarket regular afterhours; do
  core GET "/scanner/$w" > /dev/null
  echo "== $w HTTP $code"
  [ "$code" = "200" ] || continue
  tr -d '\n' < /tmp/body | sed 's/"rows":\[.*//' | head -c 600; echo
  tr -d '\n' < /tmp/body | sed 's/.*"rows":\[//' | sed 's/},{/}\n{/g' | head -50 > /tmp/rows
  n=0
  while IFS= read -r r; do
    n=$((n + 1))
    s=$(field "$r" symbol | tr -d '"')
    echo "$n $s move $(field "$r" move_pct) last $(field "$r" last) prev $(field "$r" prev_close) vol $(field "$r" window_vol) adv20 $(field "$r" adv20) vxa $(field "$r" vol_x_adv20)"
    if [ ${#s} -eq 5 ] && echo "$s" | grep -q '[WUR]$'; then
      fail "$w: top-50 $s looks like a warrant, unit or right"
    fi
    if echo "$s" | grep -qE '\.(WS[A-Z]*|WT|W|U|RT|R)$'; then
      fail "$w: top-50 $s is a dotted warrant, unit or right"
    fi
  done < /tmp/rows
  pass "$w: read $n rows"
done
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
