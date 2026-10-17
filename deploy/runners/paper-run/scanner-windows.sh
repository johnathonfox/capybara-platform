# Issue #227: what Alpaca's snapshot and calendar hold for a session that has
# closed, before a regular-hours or after-hours board is built on them. Run on
# a Saturday, so every snapshot is Friday's state at the end of after-hours.
#
# - /v2/calendar for a full day, Thanksgiving week and Christmas Eve: whether
#   an early close is in the body, and in what shape.
# - /v2/stocks/snapshots: the raw body, for a fixture.
# - 1Min bars for the whole of Friday (04:00-20:00 ET) per symbol: volume
#   before, inside and after the regular session, the last regular minute's
#   close and the last bar of the day. Set against `dailyBar` (c, v), they say
#   whether the daily bar is the 16:00 close and the regular session's volume,
#   or the day's last print and the whole day's volume.
# - The closing prints (conditions 6 and M) between 15:59:59 and 16:00:03.
# - 30Min bars from 09:30 and from 16:00, summed: whether a window's volume
#   can be read at that resolution from a start on the half hour.
#
# Read only: GETs to Alpaca's trading and market-data APIs, no order, no
# core-api call, so no flat check and no teardown. Raw bodies for fixtures are
# printed as sent, one per line with the sha256 of its own bytes.
# paper-run-deadline: 300
NEEDS_OPEN=0
SYMS="AAPL SPY SOXL NVDA TSLA"
DAY=2026-10-16
# 04:00, 09:30, 16:00 and 20:00 ET on $DAY (EDT, UTC-4).
PRE=${DAY}T08:00:00Z
OPEN=${DAY}T13:30:00Z
CLOSE=${DAY}T20:00:00Z
POST=2026-10-17T00:00:00Z

# aget URL OUT: GET with the Alpaca key in headers. Sets $code.
aget() {
  code=$(curl -sS -m 60 -o "$2" -w '%{http_code}' \
    --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
    --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
    --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
    "$1") || code=000
}

# raw LABEL FILE: one line holding the body as sent, then its sha256.
raw() {
  echo "RAW $1 $(cat "$2")"
  echo "SHA $1 $(sha256sum < "$2" | cut -d' ' -f1) bytes $(wc -c < "$2")"
}

# ---- the calendar ------------------------------------------------------------
for range in "$DAY $DAY" "2026-11-25 2026-11-30" "2026-12-24 2026-12-24"; do
  set -- $range
  aget "$TRADING/v2/calendar?start=$1&end=$2" /tmp/cal
  echo "calendar $1..$2 HTTP $code"
  raw "calendar_$1_$2" /tmp/cal
done

# ---- the snapshots -------------------------------------------------------------
list=$(echo $SYMS | tr ' ' ',')
aget "$DATA/v2/stocks/snapshots?symbols=$list&feed=sip" /tmp/snap
echo "snapshots HTTP $code"
raw snapshots_saturday /tmp/snap
aget "$DATA/v2/stocks/bars?symbols=$list&timeframe=1Day&start=$DAY&end=$DAY&feed=sip" /tmp/daily
echo "1Day bars HTTP $code"
raw daily_bars /tmp/daily

# objects FILE: the bars or trades array, one object per line.
objects() {
  sed -E 's/^.*"(bars|trades)":[{[]//' "$1" | sed 's/},{/}\n{/g' | sed 's/^"[A-Z.]*":\[//' | grep '"t":'
}

for s in $SYMS; do
  # ---- 1Min bars across the whole day, paged ----
  : > /tmp/min
  token=""
  pages=0
  while :; do
    aget "$DATA/v2/stocks/bars?symbols=$s&timeframe=1Min&start=$PRE&end=$POST&feed=sip&limit=10000${token:+&page_token=$token}" /tmp/page
    pages=$((pages + 1))
    if [ "$code" != 200 ]; then
      fail "$s 1Min HTTP $code $(head -c 300 /tmp/page)"
      break
    fi
    objects /tmp/page >> /tmp/min
    token=$(sed -n 's/.*"next_page_token":"\([^"]*\)".*/\1/p' /tmp/page | sed 's/+/%2B/g; s#/#%2F#g; s/=/%3D/g')
    [ -n "$token" ] && [ "$pages" -lt 10 ] || break
  done
  awk -v s="$s" -v rth_from="$OPEN" -v rth_to="$CLOSE" '
  function num(o, k,   re) {
    re = "\"" k "\":[-0-9.eE+]+"
    if (match(o, re)) return substr(o, RSTART + length(k) + 3, RLENGTH - length(k) - 3)
    return ""
  }
  function str(o, k,   re) {
    re = "\"" k "\":\"[^\"]*\""
    if (match(o, re)) return substr(o, RSTART + length(k) + 4, RLENGTH - length(k) - 5)
    return ""
  }
  {
    t = str($0, "t"); v = num($0, "v"); c = num($0, "c")
    n++
    if (t < rth_from) pre += v
    else if (t < rth_to) { rth += v; rth_last_c = c; rth_last_t = t }
    else { post += v; if (first_post_t == "") { first_post_t = t; first_post_o = num($0, "o"); first_post_c = c } }
    last_c = c; last_t = t
  }
  END {
    printf "MIN %s bars %d pre_v %d rth_v %d post_v %d all_v %d last_rth %s c %s first_post %s o %s c %s last %s c %s\n",
      s, n, pre, rth, post, pre + rth + post, rth_last_t, rth_last_c, first_post_t, first_post_o, first_post_c, last_t, last_c
  }' /tmp/min
  echo "-- $s: $pages 1Min page(s)"

  # ---- the closing prints ----
  aget "$DATA/v2/stocks/$s/trades?start=${DAY}T19:59:59Z&end=${DAY}T20:00:03Z&feed=sip&limit=10000" /tmp/tr
  echo "$s trades around the close HTTP $code count $(objects /tmp/tr | wc -l)"
  objects /tmp/tr | grep -E '"c":\[[^]]*"(6|M)"' | head -10 | sed "s/^/CLOSEPRINT $s /"

  # ---- 30Min bars from 09:30 and from 16:00 ----
  for from in "$OPEN $CLOSE rth" "$CLOSE $POST post"; do
    set -- $from
    aget "$DATA/v2/stocks/bars?symbols=$s&timeframe=30Min&start=$1&end=$2&feed=sip&limit=10000" /tmp/h
    objects /tmp/h | awk -v s="$s" -v w="$3" -v code="$code" '
    { if (match($0, /"v":[0-9]+/)) v += substr($0, RSTART + 4, RLENGTH - 4)
      if (match($0, /"t":"[^"]*"/)) { t = substr($0, RSTART + 5, RLENGTH - 6); if (first == "") first = t; last = t }
      n++ }
    END { printf "HALF %s %s HTTP %s bars %d v %d first %s last %s\n", s, w, code, n, v, first, last }'
  done
done
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
