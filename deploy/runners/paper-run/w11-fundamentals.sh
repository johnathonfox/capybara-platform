# W11 (#345): the stored fundamentals, the brief's section, and NVDA's raw
# Finnhub metric object (to prove the key names). Read-only GETs.
# paper-run-deadline: 60
NEEDS_OPEN=0
core GET "/watch/fundamentals?raw=NVDA"
expect 200 "watch fundamentals"
cp /tmp/body /tmp/fund.json
echo "== section"
tr -d '\n' < /tmp/fund.json | sed 's/"rows":.*//' | head -c 3000; echo
echo "== rows: symbol and the figures read"
tr '{' '\n' < /tmp/fund.json | grep '"as_of"' | grep -v '"raw":{' | sed 's/"raw":null//' | head -c 6000; echo
echo "== NVDA raw keys used and their neighbours"
for k in revenueGrowthTTMYoy revenueGrowthQuarterlyYoy grossMarginTTM operatingMarginTTM netProfitMarginTTM peTTM peExclExtraTTM peBasicExclExtraTTM psTTM; do
  v=$(grep -o "\"$k\":[-0-9.eE+]*" /tmp/fund.json | head -1); echo "$k -> ${v:-MISSING}"
done
echo "== NVDA raw key count and names containing Margin/Growth/pe/ps"
grep -o '"raw":{[^}]*}' /tmp/fund.json | tr ',' '\n' | wc -l
grep -o '"raw":{[^}]*}' /tmp/fund.json | tr ',' '\n' | grep -o '"[A-Za-z0-9]*"' | grep -i "margin\|growth\|^\"pe\|^\"ps" | tr '\n' ' '; echo
echo "== RAW_BEGIN"
grep -o '"raw":{[^}]*}' /tmp/fund.json | head -c 20000
echo; echo "== RAW_END"
