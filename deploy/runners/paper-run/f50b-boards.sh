# F-50 option B verification: after the first universe-facts run on free
# sources (2026-12-09 01:15Z), do the scanner's boards carry cap, tier,
# sector and adv20 again, and do the cap- and volume-based screens match?
# Read only, through core-api.
# paper-run-deadline: 180
NEEDS_OPEN=0
cnt() { grep -o "\"$1\":$2" /tmp/body | wc -l; }
for w in premarket regular afterhours; do
  core GET "/scanner/$w" > /dev/null
  echo "== board $w HTTP $code"
  [ "$code" = "200" ] || continue
  rows=$(grep -o '"symbol":' /tmp/body | wc -l)
  echo "board $w rows=$rows cap_null=$(cnt market_cap_usd null) tier_null=$(cnt cap_tier null) sector_null=$(cnt sector null) adv20_null=$(cnt adv20 null) dollar_vol_null=$(cnt dollar_vol null)"
  echo "board $w tiers: $(grep -o '"cap_tier":"[a-z]*"' /tmp/body | sort | uniq -c | tr '\n' ' ')"
  echo "board $w sectors: $(grep -o '"sector":"[^"]*"' /tmp/body | sort | uniq -c | sort -rn | head -11 | tr '\n' ' ')"
  # Rows without a cap, in board order, to see what the free sources miss.
  tr -d '\n' < /tmp/body | sed 's/.*"rows":\[//' | sed 's/},{/}\n{/g' \
    | grep '"market_cap_usd":null' | sed -nE 's/.*"symbol":"([^"]*)".*"dollar_vol":("?[0-9.]*"?|null).*/\1 \2/p' | head -40 | tr '\n' ';'
  echo
done
core GET "/scanner/specs" > /dev/null
echo "== specs HTTP $code: $(head -c 800 /tmp/body)"
for s in top-movers gappers-up gappers-down big-caps-moving volume-surge halted; do
  core GET "/scanner/premarket/$s" > /dev/null
  echo "spec premarket/$s HTTP $code head: $(tr -d '\n' < /tmp/body | sed 's/"rows":\[.*//' | head -c 400) rows=$(grep -o '"symbol":' /tmp/body | wc -l)"
done
echo "RESULT failures=$failures"
