# Issue #228: Massive's all-tickers snapshot as the scanner's whole-universe
# source. What one call returns on this host's plan, how long it takes, which
# blocks are populated, and how fresh they are against Alpaca's SIP for the
# same symbols. Run in each window: what is populated pre-market and after
# hours is the question the issue says to answer before relying on it.
#
# - /v2/snapshot/locale/us/markets/stocks/tickers, whole market: HTTP, time,
#   bytes, ticker count, and how many tickers carry each block (`day`, `min`,
#   `prevDay`, `lastTrade`, `lastQuote`), how many have a zero day volume, and
#   how recent their last minute bar is.
# - The same endpoint for five symbols, raw, for a fixture.
# - Alpaca's SIP latest trade for the same five, to set the minute bar's
#   time against the tape's.
#
# Read only: GETs to Massive and to Alpaca's market data, no order, no
# core-api call, so no flat check and no teardown.
# paper-run-deadline: 300
# paper-run-secrets: MASSIVE_API_KEY
NEEDS_OPEN=0
M=https://api.massive.com
SYMS=AAPL,SOXL,SPY,NVDA,TSLA

# mget URL OUT: GET from Massive with the key in a header. Sets $code and
# $secs (curl's total time for the call).
mget() {
  out=$(curl -sS -m 120 -o "$2" -w '%{http_code} %{time_total}' \
    --variable %MASSIVE_API_KEY \
    --expand-header 'Authorization: Bearer {{MASSIVE_API_KEY}}' \
    "$1") || out="000 0"
  code=${out% *}
  secs=${out#* }
}

now=$(date -u +%s)
echo "now $(date -u +%FT%TZ)"

# ---- the whole market, one call --------------------------------------------------
mget "$M/v2/snapshot/locale/us/markets/stocks/tickers" /tmp/all
echo "ALL HTTP $code secs $secs bytes $(wc -c < /tmp/all)"
if [ "$code" != 200 ]; then
  fail "whole-market snapshot HTTP $code $(head -c 400 /tmp/all)"
else
  echo "ALL tickers $(grep -o '"ticker":"' /tmp/all | wc -l)"
  for k in day min prevDay lastTrade lastQuote; do
    echo "ALL with $k $(grep -o "\"$k\":{" /tmp/all | wc -l)"
  done
  echo "ALL day.v zero $(grep -o '"day":{[^}]*}' /tmp/all | grep -c '"v":0[,}]')"
  echo "ALL min.av zero $(grep -o '"min":{[^}]*}' /tmp/all | grep -c '"av":0[,}]')"
  # Minute-bar ages against now, in minutes, bucketed.
  grep -o '"min":{[^}]*}' /tmp/all | sed -n 's/.*"t":\([0-9]*\).*/\1/p' \
    | awk -v now="$now" '{ age = (now * 1000 - $1) / 60000
        if (age < 5) a++; else if (age < 20) b++; else if (age < 60) c++; else d++
        if ($1 > newest) newest = $1 }
      END { printf "ALL min.t newest %.0f (age %.1f min) under5 %d 5-20 %d 20-60 %d older %d\n",
        newest, (now * 1000 - newest) / 60000, a, b, c, d }'
  echo "ALL first object $(sed 's/},{"ticker"/}\n{"ticker"/g' /tmp/all | sed -n 2p | head -c 1500)"
fi

# ---- five symbols, raw ------------------------------------------------------------
mget "$M/v2/snapshot/locale/us/markets/stocks/tickers?tickers=$SYMS" /tmp/few
echo "FEW HTTP $code secs $secs"
echo "RAW few $(cat /tmp/few)"
echo "SHA few $(sha256sum < /tmp/few | cut -d' ' -f1) bytes $(wc -c < /tmp/few)"

# ---- Alpaca's tape for the same five ------------------------------------------------
code=$(curl -sS -m 30 -o /tmp/lt -w '%{http_code}' \
  --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
  --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
  --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
  "$DATA/v2/stocks/trades/latest?symbols=$SYMS&feed=sip") || code=000
echo "ALPACA latest trades HTTP $code $(cat /tmp/lt)"
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
