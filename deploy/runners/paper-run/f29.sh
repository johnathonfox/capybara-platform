# F-29: a bot's dollar-sized (notional) buy is overnight-gap-checked, sized at
# notional / price (operator request 2026-10-15, reversing 2026-10-10's "keep
# DCA unchecked"). SOXL, regular session.
#
# From SOXL's statistic (GET /risk/overnight-gap/stats, p1) and the account's
# equity (the budget is 5% of it, SUBMIT_OVERNIGHT_GAP_KILL_PCT's default, set
# nowhere in the overlays), T = budget / |p1| is the dollars of SOXL that
# reach the budget. Then, as the service principal:
#   A. from flat, a notional buy of 1.25 T:
#        before: unchecked (NoSize); the risk engine judges it alone, so it is
#          placed if under the 25,000 max_notional, else 422 exceeds_notional;
#        after: 422 overnight_gap_exceeds_daily_kill, sent nowhere.
#   B. a notional buy of B = min(24000, 0.6 T): within budget, placed either
#      way; before it counts overnight_gap_unknown{NoSize}, after it is priced.
#   C. with B held, a notional buy of Y = min(24000, 1.15 T - B), if B + Y
#      crosses T: before, placed (unchecked); after, refused.
# Teardown closes SOXL and leaves the account flat.
preflight
touch_instrument SOXL.US

counter() {
  curl -sS -m 10 "$CORE/metrics" | grep -F "$1 " | awk '{s+=$NF} END {print s+0}'
}
REFUSED='overnight_gap_refused_total{reason="Breach"}'
NOSIZE='overnight_gap_unknown{reason="NoSize"}'
PRICED='overnight_gap_priced_total{source="quote"}'
snap() { echo "counters: refused $(counter "$REFUSED") nosize $(counter "$NOSIZE") priced_quote $(counter "$PRICED")"; }

broker /v2/assets/SOXL
if ! grep -q '"fractionable":true' /tmp/body; then
  echo "ABORT: SOXL is not fractionable, so a dollar-sized buy cannot be sent; nothing was sent"
  exit 5
fi

core GET /risk/overnight-gap/stats
p1=$(sed 's/.*"SOXL\.US"//' /tmp/body | grep -o '"p1_pct":"[-0-9.]*"' | head -1 | sed 's/.*:"\(.*\)"/\1/')
broker /v2/account
equity=$(sed -n 's/.*"equity":"\([0-9.]*\)".*/\1/p' /tmp/body)
if [ -z "$p1" ] || [ -z "$equity" ]; then
  echo "ABORT: no SOXL statistic ($p1) or no equity ($equity); nothing was sent"
  exit 5
fi
T=$(awk "BEGIN { p = $p1; if (p < 0) p = -p; printf \"%.2f\", ($equity * 0.05) / (p / 100) }")
A=$(px "$T * 1.25")
B=$(awk "BEGIN { b = $T * 0.6; if (b > 24000) b = 24000; printf \"%.2f\", b }")
Y=$(awk "BEGIN { y = $T * 1.15 - $B; if (y > 24000) y = 24000; printf \"%.2f\", y }")
echo "SOXL p1 $p1%, equity $equity, budget $(px "$equity * 0.05"): T = $T; A = $A, B = $B, Y = $Y"

buy() {
  k=$(coid); used "$k"
  core POST /orders "{\"client_order_id\":\"$k\",\"instrument_id\":\"SOXL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"notional\":\"$1\",\"time_in_force\":\"day\",\"strategy_id\":\"paper-run\"}"
}

# A: over budget from flat.
snap
buy "$A"
acode=$code
if grep -qF overnight_gap_exceeds_daily_kill /tmp/body; then
  echo "OUTCOME A gap-refused"
elif [ "$acode" = 202 ]; then
  echo "OUTCOME A placed (unchecked)"
  wait_status "$k" filled 30
else
  echo "OUTCOME A refused otherwise (HTTP $acode)"
fi
snap

# B: within budget.
buy "$B"
if [ "$code" = 202 ]; then
  echo "OUTCOME B placed"
  wait_status "$k" filled 30 || { finish; exit 1; }
else
  fail "B: a notional buy of $B, within budget, was not placed (HTTP $code)"
  finish
  exit 1
fi
snap
sleep 3
core GET /risk/overnight-gap/positions

# C: crosses the budget beside B.
if awk "BEGIN { exit !($B + $Y > $T) }"; then
  buy "$Y"
  if grep -qF overnight_gap_exceeds_daily_kill /tmp/body; then
    echo "OUTCOME C gap-refused"
  elif [ "$code" = 202 ]; then
    echo "OUTCOME C placed (unchecked)"
    wait_status "$k" filled 30
  else
    echo "OUTCOME C refused otherwise (HTTP $code)"
  fi
  snap
else
  echo "OUTCOME C skipped: B + Y = $(px "$B + $Y") does not cross T = $T under the 24,000 per-order sizing"
fi

core GET /risk/overnight-gap/positions
frame f29-position /v2/positions/SOXL
finish
