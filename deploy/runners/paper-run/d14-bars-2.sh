# PLAN D14, the window study (docs/verification/2026-11-29-d14-window-study.md,
# pre-registered before this ran). Read only: market-data GETs, no order, no
# core-api call, so no flat check and no teardown.
#
# Pulls, for SOXX's 30 constituents (holdings of 2026-10-22), SOXL and QQQ:
# - daily bars from 2020-06-01, for the measures' warm-up;
# - 30-minute bars from 2021-08-25 up to the study's held-back six months
#   (end 2026-05-29T04:00Z), filtered here so the log stays small: the bars
#   at the window's two edges in either daylight-saving offset (14:00/15:00Z
#   start, 19:00/20:00Z for the bar that closes at 15:30 ET), the first and
#   last bar of each session, and that session's extended-hours volume.
# All feed=sip, adjustment=all. The filtered rows are printed gzip+base64
# between D14_DATA markers, wrapped at 4,000 characters a line (a container log line over 16 KB was lost on the first try), with their
# sha256, so the analysis reads exactly what was received.
# paper-run-deadline: 1500
NEEDS_OPEN=0
# The 30-minute pull is ~1,400 pages, so it runs in two parts (d14-bars-1,
# d14-bars-2), one paper-run each. Part 1 also pulls the daily bars.
PART=2
M_START=2024-01-01T00:00:00Z
M_END=2026-05-29T04:00:00Z

SYMS="AMD,NVDA,INTC,MU,AVGO,TXN,ADI,MRVL,QCOM,KLAC,NXPI,AMAT,MPWR,LRCX,TSM,TER,SKHY,MCHP,ALAB,ON,CRDO,ASML,ENTG,TSEM,MTSI,ASX,CBRS,UMC,ARM,STM,SOXL,QQQ"
echo "captured_at $(date -u +%FT%TZ)"

# fetch TIMEFRAME START END: every page to stdout, one per line, each deleted
# once read (the 30-minute pull is ~120 pages, ~150 MB). Progress to stderr.
fetch() {
  tf="$1"; start="$2"; end="$3"; out=/tmp/page; token=""; page=0
  while :; do
    q="symbols=$SYMS&timeframe=$tf&start=$start&end=$end&limit=10000&adjustment=all&feed=sip&sort=asc"
    [ -n "$token" ] && q="$q&page_token=$token"
    # Up to four tries: one page in ~1,400 timed out on the first run.
    try=0
    while :; do
      code=$(curl -sS -m 60 -o "$out" -w '%{http_code}' \
        --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
        --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
        --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
        "$DATA/v2/stocks/bars?$q") || code=000
      try=$((try + 1))
      [ "$code" = 200 ] || [ "$try" -ge 4 ] && break
      echo "retry $tf page $page after HTTP $code" >&2
      sleep 5
    done
    if [ "$code" != 200 ]; then
      echo "FAIL $tf page $page HTTP $code: $(head -c 200 "$out")" >&2; touch /tmp/fetch_failed; return 1
    fi
    token=$(sed -n 's/.*"next_page_token":"\([^"]*\)".*/\1/p' "$out")
    cat "$out"; echo; rm -f "$out"
    page=$((page + 1))
    [ -z "$token" ] && break
    # Paced client-side: well inside the data API's per-minute limit.
    sleep 0.3
  done
  echo "$tf pages $page" >&2
}

# One bar per line, with the symbol whose array it sits in. A bar object has
# no nested object, so `{` starts exactly one bar or one symbol's array.
extract() {
  tr '{' '\n' | awk '
function num(s, k) {
  if (match(s, "\"" k "\":[-0-9.eE+]+")) return substr(s, RSTART + length(k) + 3, RLENGTH - length(k) - 3)
  return ""
}
{
  line = $0
  if (match(line, "\"t\":\"[^\"]+\"")) {
    t = substr(line, RSTART + 5, RLENGTH - 6)
    print sym "," t "," num(line, "o") "," num(line, "h") "," num(line, "l") "," num(line, "c") "," num(line, "v")
  }
  # A symbol name opening its array: at the end of this line (`"SYM":[`).
  if (match(line, "\"[A-Z.]+\":\\[$")) sym = substr(line, RSTART + 1, RLENGTH - 4)
}'
}

: > /tmp/out
if [ "$PART" = 1 ]; then
  fetch 1Day 2020-06-01T00:00:00Z 2026-05-29T04:00:00Z | extract | awk -F, '{ print "D," $1 "," substr($2, 1, 10) "," $3 "," $4 "," $5 "," $6 "," $7 }' > /tmp/out
fi
echo "part $PART: daily rows $(wc -l < /tmp/out)"

fetch 30Min "$M_START" "$M_END" | extract | awk -F, '
{
  sym = $1; t = $2; hm = substr(t, 12, 5); hour = substr(t, 12, 2) + 0; date = substr(t, 1, 10)
  # The ET session a bar belongs to: before 06:00Z it is the previous day
  # evening, marked with a trailing "-" and resolved by the analysis.
  key = (hour < 6) ? date "-" : date
  if (hm == "14:00" || hm == "15:00" || hm == "19:00" || hm == "20:00") print "M," sym "," substr(t, 1, 16) "," $3 "," $6 "," $7
  k = sym "," key
  if (!(k in first)) { first[k] = substr(t, 1, 16) "," $3; order[++n] = k }
  last[k] = substr(t, 1, 16) "," $6
  # Extended-hours volume, safe in either offset: before 13:00Z is
  # pre-market, from 21:00Z (or before 06:00Z) after hours.
  if (hour >= 6 && hour < 13) pre[k] += $7
  if (hour >= 21 || hour < 6) ah[k] += $7
}
END {
  for (i = 1; i <= n; i++) { k = order[i]; print "S," k "," first[k] "," last[k] "," pre[k] + 0 "," ah[k] + 0 }
}' >> /tmp/out
if [ -e /tmp/fetch_failed ]; then fail "a bars page failed; data incomplete"; echo "RESULT failures=$failures"; exit 4; fi
echo "total rows $(wc -l < /tmp/out) bytes $(wc -c < /tmp/out)"
echo "rows by kind: $(cut -c1 /tmp/out | sort | uniq -c | tr '\n' ' ')"
echo "symbols seen: $(cut -d, -f2 /tmp/out | sort -u | tr '\n' ' ')"

gzip -9cn /tmp/out > /tmp/out.gz
echo "D14_DATA part $PART sha256(raw) $(sha256sum < /tmp/out | cut -c1-64) sha256(gz) $(sha256sum < /tmp/out.gz | cut -c1-64) gz_bytes $(wc -c < /tmp/out.gz)"
echo "D14_DATA_BEGIN"
base64 /tmp/out.gz | tr -d '\n' | fold -w 4000
echo
echo "D14_DATA_END"
echo "RESULT read-only; nothing was sent; failures=$failures"
[ "$failures" -eq 0 ]
