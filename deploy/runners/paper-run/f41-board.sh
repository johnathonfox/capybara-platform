# F-41 on the paper host: today's split symbols on the published boards,
# read-only, through core-api. Prints each window's header, top 10 and the
# smallest move it still ranks, then every row carrying a `split` tag and
# where each of today's split symbols ranks. A split symbol off the board is
# read from Alpaca's snapshot and its move put on today's share basis, to
# show it is off for its size and not for a fault. Fails on one of them
# published without its tag, or still ranked on a move over 100%.
# Sends no order, so no preflight and no teardown.
# paper-run-deadline: 120
NEEDS_OPEN=0

field() { echo "$1" | sed -nE "s/.*\"$2\":(\"[^\"]*\"|[^,}]*).*/\1/p" | tr -d '"'; }
# today's splits: symbol and old shares per new share (all 1-for-N reverse)
SPLITS="AMTD:60 CAPS:30 FRGT:10 GP:5 INNI:200 OBAI:20"

for w in premarket regular afterhours; do
  core GET "/scanner/$w" > /dev/null
  echo "== $w HTTP $code"
  [ "$code" = "200" ] || continue
  tr -d '\n' < /tmp/body | sed 's/"rows":\[.*//' | head -c 600; echo
  grep -q '"rows":\[' /tmp/body || { pass "$w: no board published"; continue; }
  tr -d '\n' < /tmp/body | sed 's/.*"rows":\[//' | sed 's/},{/}\n{/g' > /tmp/rows
  n=0; tagged=0; cut=
  while IFS= read -r r || [ -n "$r" ]; do
    n=$((n + 1))
    s=$(field "$r" symbol); sp=$(field "$r" split); g=$(field "$r" gap_pct)
    line="$n $s gap $g last $(field "$r" last) prev $(field "$r" prev_close) vol $(field "$r" window_vol) split ${sp:-none}"
    [ "$n" -le 10 ] && echo "top $line"
    cut=$g
    [ -n "$sp" ] && { tagged=$((tagged + 1)); echo "tagged $line"; }
    for e in $SPLITS; do
      [ "${e%%:*}" = "$s" ] || continue
      echo "today-split $line"
      [ -n "$sp" ] || fail "$w: $s is published without its split tag"
      if awk -v m="$g" 'BEGIN { exit !(m > 100 || m < -100) }'; then
        fail "$w: $s still ranks on $g%"
      fi
      echo "$s" >> /tmp/onboard
    done
  done < /tmp/rows
  echo "$w: smallest ranked move $cut% at rank $n"
  pass "$w: read $n rows, $tagged tagged split"
done

for e in $SPLITS; do
  s=${e%%:*}; k=${e##*:}
  grep -qx "$s" /tmp/onboard 2>/dev/null && continue
  code=$(curl -sS -m 30 -o /tmp/snap -w '%{http_code}' \
    --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
    --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
    --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
    "$DATA/v2/stocks/$s/snapshot?feed=sip") || code=000
  p=$(tr -d '\n' < /tmp/snap | sed -n 's/.*"latestTrade":{[^}]*"p":\([0-9.e-]*\).*/\1/p')
  t=$(tr -d '\n' < /tmp/snap | sed -n 's/.*"latestTrade":{[^}]*"t":"\([^"]*\)".*/\1/p')
  c=$(tr -d '\n' < /tmp/snap | sed -n 's/.*"prevDailyBar":{[^}]*"c":\([0-9.e-]*\).*/\1/p')
  if [ -n "$p" ] && [ -n "$c" ]; then
    echo "off-board $s HTTP $code last $p at $t prev $c raw $(awk -v p="$p" -v c="$c" 'BEGIN { printf "%.4f", (p - c) / c * 100 }')% on today's basis prev $(awk -v c="$c" -v k="$k" 'BEGIN { printf "%.4f", c * k }') gap $(awk -v p="$p" -v c="$c" -v k="$k" 'BEGIN { printf "%.4f", (p - c * k) / (c * k) * 100 }')%"
  else
    echo "off-board $s HTTP $code (no last or previous close in the snapshot)"
  fi
done
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
