# F-41 on the paper host: today's split symbols on the published boards,
# read-only, through core-api. Prints each window's header and top 10, then
# every row carrying a `split` tag and where each of today's split symbols
# ranks. Fails on one of them published without its tag, or still ranked
# on a move a split explains (over 100%).
# Sends no order, so no preflight and no teardown.
# paper-run-deadline: 120
NEEDS_OPEN=0

field() { echo "$1" | sed -nE "s/.*\"$2\":(\"[^\"]*\"|[^,}]*).*/\1/p"; }
SPLITS="AMTD CAPS FRGT GP INNI OBAI"

for w in premarket regular afterhours; do
  core GET "/scanner/$w" > /dev/null
  echo "== $w HTTP $code"
  [ "$code" = "200" ] || continue
  tr -d '\n' < /tmp/body | sed 's/"rows":\[.*//' | head -c 600; echo
  tr -d '\n' < /tmp/body | sed 's/.*"rows":\[//' | sed 's/},{/}\n{/g' > /tmp/rows
  n=0; tagged=0
  while IFS= read -r r; do
    n=$((n + 1))
    s=$(field "$r" symbol | tr -d '"')
    sp=$(field "$r" split | tr -d '"')
    mv=$(field "$r" move_pct | tr -d '"')
    line="$n $s move $mv last $(field "$r" last) prev $(field "$r" prev_close) vol $(field "$r" window_vol) split ${sp:-none}"
    [ "$n" -le 10 ] && echo "top $line"
    [ -n "$sp" ] && { tagged=$((tagged + 1)); echo "tagged $line"; }
    case " $SPLITS " in
      *" $s "*)
        echo "today-split $line"
        [ -n "$sp" ] || fail "$w: $s is published without its split tag"
        if awk -v m="$mv" 'BEGIN { exit !(m > 100 || m < -100) }'; then
          fail "$w: $s still ranks on $mv%"
        fi
        ;;
    esac
  done < /tmp/rows
  pass "$w: read $n rows, $tagged tagged split"
done
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
