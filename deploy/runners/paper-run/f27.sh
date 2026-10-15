# F-27: a deep buy limit beside a held position is judged on what is held at
# the market (PLAN "F-27 paper"). SOXL, regular session.
#
# The gate used to price the whole resulting position at the order's limit,
# so a buy limit far under the bid made the shares already held look cheap.
# This builds a SOXL long worth about 75% of the gap budget with dollar-sized
# buys (gap-checked since `F-29`, 2026-10-15; each step stays within the
# budget, so each is placed), then a bot sends a qty
# buy limit at half the bid, sized so that:
#   - priced the old way, the whole result at the limit, it is well inside
#     the budget: the gate passes it and it is placed (and rests, far from the
#     market; teardown cancels it);
#   - priced the F-27 way, the held shares at the market and only the order's
#     own at its limit, it is over: refused 422, naming both prices.
# Run on a build without F-27 first (OUTCOME placed), then on one with it
# (OUTCOME refused).
preflight
touch_instrument SOXL.US

broker /v2/assets/SOXL
if ! grep -q '"fractionable":true' /tmp/body; then
  echo "ABORT: SOXL is not fractionable, so a dollar-sized buy cannot build the position; nothing was sent"
  exit 5
fi

# held: read the SOXL position (qty, market value) and the gate's view of it
# (worst case, budget). Sets q_held, v_held, worst, budget, frac (worst/budget).
held() {
  broker /v2/positions/SOXL
  q_held=$(sed -n 's/.*"qty":"\([0-9.]*\)".*/\1/p' /tmp/body)
  v_held=$(sed -n 's/.*"market_value":"\([0-9.]*\)".*/\1/p' /tmp/body)
  core GET /risk/overnight-gap/positions
  # The account holds only SOXL here (preflight), so its figures are the
  # only ones in the body.
  worst=$(sed -n 's/.*"worst_case":"\([0-9.]*\)".*/\1/p' /tmp/body)
  budget=$(sed -n 's/.*"budget":"\([0-9.]*\)".*/\1/p' /tmp/body)
  frac=$(awk "BEGIN { printf \"%.4f\", $worst / $budget }")
  echo "held: $q_held SOXL worth $v_held; gap worst case $worst of budget $budget (used $frac)"
}

buy_dollars() {
  b=$(coid); used "$b"
  core POST /orders "{\"client_order_id\":\"$b\",\"instrument_id\":\"SOXL.US\",\"side\":\"buy\",\"order_type\":\"market\",\"notional\":\"$1\",\"time_in_force\":\"day\",\"strategy_id\":\"paper-run\"}"
  if [ "$code" != 202 ]; then fail "dollar-sized buy of $1 (HTTP $code)"; finish; exit 1; fi
  wait_status "$b" filled 30 || { finish; exit 1; }
  sleep 3
}

buy_dollars 20000
held
if [ -z "$worst" ] || [ -z "$budget" ]; then
  fail "the gate's view of the SOXL position has no figures"
  finish
  exit 1
fi
# Bring the long to about 75% of the budget, in steps under max_notional.
extra=$(awk "BEGIN { e = (0.75 / $frac - 1) * $v_held; printf \"%.2f\", (e > 24000 ? 24000 : e) }")
if awk "BEGIN { exit !($extra > 50) }"; then
  buy_dollars "$extra"
  held
fi
if awk "BEGIN { exit !($frac > 0.85 || $frac < 0.6) }"; then
  fail "the long is at $frac of the budget, outside 0.6..0.85; the order cannot be sized"
  finish
  exit 1
fi

quote SOXL
lim=$(px "$bid * 0.5")
# The threshold the order's own value must cross: (1 - used) of the budget's
# worth of exposure, i.e. (1 - used) / used x v_held. Sized 1.6x over it.
q=$(awk "BEGIN { n = 1.6 * (1 - $frac) / $frac * $v_held / $lim; printf \"%d\", n + 1 }")
old=$(awk "BEGIN { printf \"%.4f\", ($q_held + $q) * $lim / ($v_held / $frac) }")
new=$(awk "BEGIN { printf \"%.4f\", $frac + $q * $lim / ($v_held / $frac) }")
echo "order: buy $q SOXL at a limit of $lim (bid $bid); budget used, priced at the limit: $old; held at the market: $new"
if awk "BEGIN { exit !($old >= 0.9 || $new <= 1.05) }"; then
  fail "no order size separates the two pricings here (old $old, new $new)"
  finish
  exit 1
fi

o=$(coid); used "$o"
core POST /orders "{\"client_order_id\":\"$o\",\"instrument_id\":\"SOXL.US\",\"side\":\"buy\",\"order_type\":\"limit\",\"limit_price\":\"$lim\",\"qty\":\"$q\",\"time_in_force\":\"day\",\"strategy_id\":\"paper-run\"}"
case "$code" in
  202)
    echo "OUTCOME placed"
    wait_status "$o" new 30
    ;;
  422)
    echo "OUTCOME refused"
    expect_body overnight_gap_exceeds_daily_kill "the gap gate refused it"
    expect_body "held at" "the refusal names the held shares' market price"
    ;;
  *) fail "the deep limit answered HTTP $code" ;;
esac
frame f27-position /v2/positions/SOXL
finish
