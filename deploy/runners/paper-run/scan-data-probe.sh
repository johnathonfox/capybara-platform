# Scanner data check (operator 2026-12-07, after the Signal8 review): what
# this host's Massive plan returns for short interest, short volume and free
# float, how fresh and how complete, and whether the host reaches Nasdaq
# Trader's public trading-halts feed. Read only: GETs, no order, no core-api.
# paper-run-deadline: 300
# paper-run-secrets: MASSIVE_API_KEY
NEEDS_OPEN=0
M=https://api.massive.com
mget() {
  out=$(curl -sS -m 60 -o "$2" -w '%{http_code} %{time_total}' \
    --variable %MASSIVE_API_KEY \
    --expand-header 'Authorization: Bearer {{MASSIVE_API_KEY}}' \
    "$1") || out="000 0"
  code=${out% *}; secs=${out#* }
}
for t in AAPL GME SOXL FFAI CHGA; do
  mget "$M/stocks/v1/short-interest?ticker=$t&limit=2&sort=settlement_date.desc" /tmp/si
  echo "== SI $t HTTP $code ${secs}s: $(head -c 700 /tmp/si)"
  mget "$M/stocks/vX/float?ticker=$t" /tmp/fl
  echo "== FLOAT $t HTTP $code ${secs}s: $(head -c 500 /tmp/fl)"
done
mget "$M/stocks/v1/short-volume?ticker=SOXL&limit=1&sort=date.desc" /tmp/sv
echo "== SHORTVOL SOXL HTTP $code: $(head -c 600 /tmp/sv)"
# Coverage: one bulk page of each, how many rows and whether it pages on.
mget "$M/stocks/vX/float?limit=5000" /tmp/flb
echo "== FLOAT bulk HTTP $code ${secs}s rows=$(grep -o '"ticker"' /tmp/flb | wc -l) next=$(grep -c next_url /tmp/flb) dates=$(grep -o '"effective_date":"[0-9-]*"' /tmp/flb | sort | uniq -c | sort -rn | head -3 | tr '\n' ' ')"
mget "$M/stocks/v1/short-interest?limit=50000&sort=settlement_date.desc" /tmp/sib
echo "== SI bulk HTTP $code ${secs}s rows=$(grep -o '"ticker"' /tmp/sib | wc -l) next=$(grep -c next_url /tmp/sib) dates=$(grep -o '"settlement_date":"[0-9-]*"' /tmp/sib | sort | uniq -c | sort -rn | head -3 | tr '\n' ' ')"
# Nasdaq Trader's public halts RSS: reachable from the host at all?
hc=$(curl -sS -m 20 -o /tmp/halts -w '%{http_code}' 'https://www.nasdaqtrader.com/rss.aspx?feed=tradehalts') || hc=000
echo "== HALTS RSS HTTP $hc items=$(grep -o '<item>' /tmp/halts 2>/dev/null | wc -l) sample=$(grep -o '<ndaq:IssueSymbol>[^<]*' /tmp/halts 2>/dev/null | head -5 | tr '\n' ' ')"
echo "== curl: $(curl --version | head -1) | ws: $(curl --version | grep -o 'wss\? ' | tr '\n' ' ')"
echo "RESULT failures=$failures"
