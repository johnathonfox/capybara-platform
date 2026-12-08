# Scanner data check, part 2: the first run 429'd from the sixth Massive call
# on. Is that the free plan's 5 calls a minute (BACKLOG F-50) or a per-
# endpoint limit? Wait out the minute, then 4 calls, wait, 4 more. Read only.
# paper-run-deadline: 300
# paper-run-secrets: MASSIVE_API_KEY
NEEDS_OPEN=0
M=https://api.massive.com
mget() {
  out=$(curl -sS -m 60 -o "$2" -D /tmp/hdr -w '%{http_code}' \
    --variable %MASSIVE_API_KEY \
    --expand-header 'Authorization: Bearer {{MASSIVE_API_KEY}}' \
    "$1") || out="000"
  code=$out
}
sleep 65
for u in "/v3/reference/tickers/AAPL" "/stocks/vX/float?ticker=SOXL" "/stocks/v1/short-interest?ticker=FFAI&limit=1&sort=settlement_date.desc" "/stocks/vX/float?ticker=FFAI"; do
  mget "$M$u" /tmp/b; echo "== A $u HTTP $code $(head -c 300 /tmp/b) $(grep -i 'ratelimit\|retry' /tmp/hdr | tr -d '\r' | tr '\n' ' ')"
done
sleep 65
for u in "/stocks/vX/float?limit=5000" "/stocks/v1/short-interest?limit=50000&settlement_date=2026-11-13" "/stocks/v1/short-volume?ticker=SOXL&limit=1&sort=date.desc" "/v3/reference/tickers/MSFT" "/v3/reference/tickers/NVDA" "/v3/reference/tickers/AMD"; do
  mget "$M$u" /tmp/b; echo "== B $u HTTP $code rows=$(grep -o '"ticker"' /tmp/b | wc -l) next=$(grep -c next_url /tmp/b) $(head -c 200 /tmp/b)"
done
echo "RESULT failures=$failures"
