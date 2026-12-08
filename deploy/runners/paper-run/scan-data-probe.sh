# F-50 option B (operator 2026-12-08, "go with b"): can the paper host read
# the free sources that replace Massive in universe-facts? SEC EDGAR (tickers
# with exchange, XBRL frames for shares outstanding, submissions for SIC) and
# Nasdaq Trader's symbol directory (ETF flag, security names). Read only.
# A generic client name for the probe; the job's contact is the operator's
# to set.
# paper-run-deadline: 180
NEEDS_OPEN=0
UA='Capybara-platform research probe'
g() { code=$(curl -sS -m 60 -A "$UA" -H 'Accept-Encoding: gzip' --compressed -o /tmp/b -w '%{http_code} %{time_total}s' "$1") || code="000"; echo "== $2 HTTP $code bytes=$(wc -c < /tmp/b)"; }
g https://www.sec.gov/files/company_tickers_exchange.json TICKERS
echo "== TICKERS head: $(head -c 300 /tmp/b)"
echo "== TICKERS rows: $(grep -o '\],\[' /tmp/b | wc -l) AAPL: $(grep -o '\[[0-9]*,"Apple Inc[^]]*\]' /tmp/b | head -1) BRK: $(grep -o '\[[0-9]*,"BERKSHIRE[^]]*\]' /tmp/b | head -2 | tr '\n' ' ')"
for p in CY2026Q3I CY2026Q2I; do
  g "https://data.sec.gov/api/xbrl/frames/dei/EntityCommonStockSharesOutstanding/shares/$p.json" "FRAME-$p"
  echo "== FRAME-$p entities=$(grep -o '"cik":' /tmp/b | wc -l) head: $(head -c 400 /tmp/b)"
  echo "== FRAME-$p AAPL: $(grep -o '{[^{}]*"cik":320193[^{}]*}' /tmp/b) GOOGL: $(grep -o '{[^{}]*"cik":1652044[^{}]*}' /tmp/b)"
done
g "https://data.sec.gov/api/xbrl/frames/us-gaap/WeightedAverageNumberOfSharesOutstandingBasic/shares/CY2026Q3.json" "FRAME-WASO"
echo "== FRAME-WASO entities=$(grep -o '"cik":' /tmp/b | wc -l) GOOGL: $(grep -o '{[^{}]*"cik":1652044[^{}]*}' /tmp/b)"
g "https://data.sec.gov/submissions/CIK0000320193.json" SUBMISSIONS-AAPL
echo "== SUB AAPL: $(grep -o '"sic":"[0-9]*","sicDescription":"[^"]*"' /tmp/b) $(grep -o '"tickers":\[[^]]*\]' /tmp/b) $(grep -o '"exchanges":\[[^]]*\]' /tmp/b)"
g https://www.nasdaqtrader.com/dynamic/SymDir/nasdaqlisted.txt NASDAQLISTED
echo "== NL head: $(head -3 /tmp/b | tr '\n' '|') lines=$(wc -l < /tmp/b) etf=$(awk -F'|' '$7=="Y"' /tmp/b | wc -l)"
g https://www.nasdaqtrader.com/dynamic/SymDir/otherlisted.txt OTHERLISTED
echo "== OL head: $(head -3 /tmp/b | tr '\n' '|') lines=$(wc -l < /tmp/b) etf=$(awk -F'|' '$5=="Y"' /tmp/b | wc -l)"
echo "== OL samples: $(grep -iE 'warrant|unit|right|preferred|depositary' /tmp/b | head -6 | cut -d'|' -f1-3 | tr '\n' ';')"
echo "RESULT failures=$failures"
