# ETF look-through, slice S0 (operator 2026-10-24: "run the probes and add the
# toggle"): where an ETF's holdings can come from, before anything is built.
# The operator chooses the source on an admin toggle (massive | ishares | off);
# this run says what each option returns from this host today.
#
# - Massive ETF Global constituents (`/etf-global/v1/constituents`, a paid
#   add-on; the key is on Stocks Starter, so a refusal is expected): is the key
#   entitled; does an unbounded query mix effective dates; what SOXL's own rows
#   hold (swaps, cash, stocks); the weight units; vendor lag; coverage of SMH
#   and QQQ beyond iShares funds; point-in-time history; profiles (status only).
# - Massive news `insights` sentiment labels for INTC and AMD (NVDA's are in
#   crates/context-sources/tests/fixtures/massive/news_nvda.json).
# - iShares' daily SOXX holdings file (free; SOXL and SOXS track the same
#   index): does this host reach it, and in what shape.
# - Alpaca asset records for SOXS, SOXX and TQQQ: names and margin fields.
#
# Read only: GETs to Massive, iShares and Alpaca's trading API. No order, no
# core-api call, so no flat check and no teardown. Every kept body is printed
# with its HTTP code, the sha256 and byte count of its exact bytes, and again
# as base64, so a fixture can be rebuilt byte for byte.
#
# The run of 2026-10-24 (paper-run run 40140074720, record
# docs/verification/2026-10-24-etf-holdings-probe.md) used this file as of
# paper-run commit dc7eb88. Since then, for reruns:
# - a failed call leaves no stale body to keep;
# - KEEP lines carry the HTTP code;
# - the iShares labels are unique;
# - the Alpaca reads send the same User-Agent.
# paper-run-deadline: 300
# paper-run-secrets: MASSIVE_API_KEY
NEEDS_OPEN=0
M=https://api.massive.com
UA=capybara-paper-probe/1

# mget URL OUT: GET from Massive with the key in a header. Sets $code. A
# failed call leaves OUT empty, never the previous call's body.
mget() {
  : > "$2"
  code=$(curl -sS -m 60 -A "$UA" -o "$2" -w '%{http_code}' \
    --variable %MASSIVE_API_KEY \
    --expand-header 'Authorization: Bearer {{MASSIVE_API_KEY}}' \
    "$1") || code=000
}

# keep NAME FILE CODE: the exact bytes, for a fixture, when there are any.
keep() {
  [ -s "$2" ] || { echo "KEEP $1 HTTP $3 no body"; return 0; }
  echo "KEEP $1 HTTP $3 sha256 $(sha256sum < "$2" | cut -c1-64) bytes $(wc -c < "$2") b64 $(base64 -w0 < "$2")"
}

# summary FILE: what a constituents page holds (counts only; weights summed
# with awk, a probe's arithmetic, never the platform's).
summary() {
  rows=$(grep -o '"composite_ticker"' "$1" | wc -l)
  dates=$(grep -o '"effective_date":"[0-9-]*"' "$1" | sort -u | tr '\n' ' ')
  procs=$(grep -o '"processed_date":"[0-9-]*"' "$1" | sort -u | head -3 | tr '\n' ' ')
  wsum=$(grep -o '"weight":[-0-9.eE]*' "$1" | cut -d: -f2 | awk '{s+=$1} END {printf "%.6f", s}')
  types=$(grep -o '"security_type":"[^"]*"' "$1" | sort | uniq -c | tr '\n' ' ')
  classes=$(grep -o '"asset_class":"[^"]*"' "$1" | sort | uniq -c | tr '\n' ' ')
  nxt=$(grep -c '"next_url"' "$1")
  echo "   rows $rows; effective dates: $dates; processed: $procs; weight sum $wsum; next_url $nxt"
  echo "   security_type: $types"
  echo "   asset_class: $classes"
}

# ---- Massive ETF Global: constituents -----------------------------------------
echo "-- M1 SOXX constituents, unbounded"
mget "$M/etf-global/v1/constituents?composite_ticker=SOXX&limit=100" /tmp/m1
echo "M1 HTTP $code bytes $(wc -c < /tmp/m1)"
if [ "$code" = 200 ]; then
  summary /tmp/m1
  keep m1-soxx-unbounded /tmp/m1 "$code"
  for f in SOXX SOXL SMH QQQ; do
    echo "-- M2 $f latest snapshot date"
    mget "$M/etf-global/v1/constituents?composite_ticker=$f&effective_date.gte=2026-10-14&effective_date.lte=2026-10-24&sort=effective_date.desc&limit=1" /tmp/m2
    d=$(grep -o '"effective_date":"[0-9-]*"' /tmp/m2 | head -1 | cut -d'"' -f4)
    echo "M2 $f HTTP $code latest effective_date '${d}' $(head -c 600 /tmp/m2)"
    [ -n "$d" ] || continue
    echo "-- M3 $f snapshot $d"
    mget "$M/etf-global/v1/constituents?composite_ticker=$f&effective_date=$d&limit=1000" /tmp/m3
    echo "M3 $f HTTP $code bytes $(wc -c < /tmp/m3)"
    summary /tmp/m3
    if [ "$code" = 200 ]; then keep "m3-$(echo "$f" | tr 'A-Z' 'a-z')-$d" /tmp/m3 "$code"; fi
    sleep 0.3
  done
  echo "-- M5 SOXX history, on or before 2026-10-02"
  mget "$M/etf-global/v1/constituents?composite_ticker=SOXX&effective_date.lte=2026-10-02&sort=effective_date.desc&limit=1" /tmp/m5
  echo "M5 HTTP $code $(head -c 600 /tmp/m5)"
else
  echo "M1 body: $(head -c 600 /tmp/m1)"
  if [ "$code" != 000 ]; then keep m1-refusal /tmp/m1 "$code"; fi
  mget "$M/etf-global/v1/constituents?composite_ticker=QQQ&limit=1" /tmp/m4
  echo "M4 QQQ HTTP $code $(head -c 300 /tmp/m4)"
fi
echo "-- M6 SOXL profile (status only)"
mget "$M/etf-global/v1/profiles?composite_ticker=SOXL" /tmp/m6
echo "M6 HTTP $code $(head -c 300 /tmp/m6)"

# ---- Massive news: per-ticker sentiment labels -----------------------------------
for t in INTC AMD; do
  echo "-- M7 news $t"
  mget "$M/v2/reference/news?ticker=$t&limit=10&order=desc&sort=published_utc" /tmp/m7
  ins=$(grep -o '"insights"' /tmp/m7 | wc -l)
  labels=$(grep -o '"ticker":"[A-Z.]*","sentiment":"[a-z]*"' /tmp/m7 | sort | uniq -c | tr '\n' ' ')
  echo "M7 $t HTTP $code bytes $(wc -c < /tmp/m7) articles-with-insights $ins labels: $labels"
  if [ "$code" = 200 ]; then keep "m7-news-$(echo "$t" | tr 'A-Z' 'a-z')" /tmp/m7 "$code"; fi
  sleep 0.3
done

# ---- iShares: SOXX's daily holdings file ------------------------------------------
I=https://www.ishares.com/us/products/239705
n=0
for path in \
  "ishares-semiconductor-etf/1467271812596.ajax?fileType=csv&fileName=SOXX_holdings&dataType=fund" \
  "ishares-phlx-semiconductor-etf/1467271812596.ajax?fileType=csv&fileName=SOXX_holdings&dataType=fund" \
  "ishares-semiconductor-etf/latest-holdings.csv"; do
  n=$((n + 1))
  echo "-- I$n $path"
  : > /tmp/ish
  out=$(curl -sS -m 60 -L -A "$UA" -o /tmp/ish -w '%{http_code} %{content_type} %{url_effective}' "$I/$path") || out="000 - -"
  echo "I HTTP $out bytes $(wc -c < /tmp/ish) lines $(wc -l < /tmp/ish)"
  if head -c 200 /tmp/ish | grep -qi '<html\|<!doctype'; then
    echo "   html, not a file: $(head -c 300 /tmp/ish | tr '\n' ' ')"
  else
    echo "   first 14 lines:"
    head -14 /tmp/ish | sed 's/^/   | /'
    case "$out" in 200*) keep "ishares-soxx-$n" /tmp/ish 200 ;; esac
  fi
  sleep 1
done

# ---- Alpaca: fund asset records ----------------------------------------------------
for s in SOXS SOXX TQQQ; do
  : > /tmp/asset
  code=$(curl -sS -m 30 -A "$UA" -o /tmp/asset -w '%{http_code}' \
    --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
    --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
    --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
    "$TRADING/v2/assets/$s") || code=000
  echo "A1 $s HTTP $code $(cat /tmp/asset)"
  if [ "$code" = 200 ]; then keep "asset-$(echo "$s" | tr 'A-Z' 'a-z')" /tmp/asset "$code"; fi
done
echo "RESULT read-only; nothing was sent"
