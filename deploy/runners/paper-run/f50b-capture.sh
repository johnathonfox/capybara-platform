# F-50 option B (operator 2026-12-08, "go with b"): golden-fixture capture
# for the free sources replacing Massive in universe-facts. Read only. Every
# body is printed gzip+base64 between markers with the sha256 and byte count
# of the decoded body curl saved (--compressed: the bytes a gzip-aware client
# hands its parser), so a fixture saved from the log is checked against it.
# SEC's www host (company_tickers_exchange.json) needs the operator's contact
# in the User-Agent and is NOT captured here; data.sec.gov accepts a generic
# client name.
# paper-run-deadline: 300
NEEDS_OPEN=0
UA='Capybara-platform research probe'
cap() {  # cap NAME URL
  code=$(curl -sS -m 90 -A "$UA" --compressed -o /tmp/b -w '%{http_code}' "$2") || code=000
  echo "$1 HTTP $code bytes $(wc -c < /tmp/b) url $2"
  if [ "$code" = 200 ]; then
    echo "$1 sha256 $(sha256sum < /tmp/b | cut -d' ' -f1)"
    echo "$1_GZB64_BEGIN"; gzip -9cn /tmp/b | base64; echo "$1_GZB64_END"
  else
    echo "$1 body: $(head -c 300 /tmp/b)"
  fi
}
echo "captured_at $(date -u +%FT%TZ)"
cap NASDAQLISTED https://www.nasdaqtrader.com/dynamic/SymDir/nasdaqlisted.txt
cap OTHERLISTED https://www.nasdaqtrader.com/dynamic/SymDir/otherlisted.txt
cap DEI_CY2026Q3I https://data.sec.gov/api/xbrl/frames/dei/EntityCommonStockSharesOutstanding/shares/CY2026Q3I.json
cap WASO_CY2026Q3 https://data.sec.gov/api/xbrl/frames/us-gaap/WeightedAverageNumberOfSharesOutstandingBasic/shares/CY2026Q3.json
for p in CY2026Q4I CY2026Q1I CY2025Q4I; do
  code=$(curl -sS -m 90 -A "$UA" --compressed -o /tmp/b -w '%{http_code}' "https://data.sec.gov/api/xbrl/frames/dei/EntityCommonStockSharesOutstanding/shares/$p.json") || code=000
  echo "PROBE dei $p HTTP $code bytes $(wc -c < /tmp/b) entities $(grep -o '"cik":' /tmp/b | wc -l) head $(head -c 160 /tmp/b)"
done
code=$(curl -sS -m 90 -A "$UA" --compressed -o /tmp/b -w '%{http_code}' "https://data.sec.gov/api/xbrl/frames/us-gaap/WeightedAverageNumberOfSharesOutstandingBasic/shares/CY2026Q4.json") || code=000
echo "PROBE waso CY2026Q4 HTTP $code bytes $(wc -c < /tmp/b) head $(head -c 160 /tmp/b)"
for c in 0000320193 0001652044 0001067983 0001046179; do
  cap "SUB_$c" "https://data.sec.gov/submissions/CIK$c.json"
  sleep 1
done
# Alpaca's spelling of punctuated symbols on the scanner's venues, to map the
# symbol directory's ACT/CQS spellings onto.
broker "/v2/assets?status=active&asset_class=us_equity"
echo "ASSETS HTTP $code bytes $(wc -c < /tmp/body)"
tr '{' '\n' < /tmp/body | grep '"tradable":true' | grep -E '"exchange":"(NYSE|NASDAQ|ARCA|BATS|AMEX)"' \
  | sed -n 's/.*"symbol":"\([^"]*\)".*/\1/p' > /tmp/syms
echo "ASSETS universe $(wc -l < /tmp/syms) punctuated $(grep -c '[^A-Z]' /tmp/syms)"
echo "ASSETS punctuated sample: $(grep '[^A-Z]' /tmp/syms | head -80 | tr '\n' ' ')"
echo "RESULT failures=$failures"
