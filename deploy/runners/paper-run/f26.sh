# F-26: what a partly filled bracket entry's legs look like at the broker,
# and what becomes of them when the parent is cancelled (BACKLOG F-26, "measure
# the shapes on paper first"). AAPL, regular session. Measurement only: it
# changes no code path, and every share it buys is closed by teardown.
#
# A partial fill cannot be asked for: Alpaca paper fills an eligible order in
# part "for a random size 10% of the time" (F-23's run). Each attempt rests a
# bracket BUY LIMIT for 5 AAPL at the bid (take profit +10%, stop -10%) and
# polls each second:
#   - partially_filled: record the order with nested=true (the legs while the
#     parent still works), core-api's protection view of the filled shares,
#     then cancel through core-api and record the order and the account again;
#     then wait past one protective sweep (core-api's RECONCILE_INTERVAL_SECS,
#     60 s by default and unset on devbox) and record them once more, to see
#     what the sweep made of what was left;
#   - filled in full: close, retry;
#   - nothing within F26_WAIT seconds: cancel, retry.
# The cancel is core-api's symbol-scoped one, which lists `status=open`. That
# excludes `held`, so while the parent is partly filled it cancels the parent
# alone, as bot-runtime's `POST /orders/working/cancel` of a stale entry does.
# `status=open` also hides a held leg from `is_flat`, so every order still live
# at the broker, held included, is read from `status=all` after teardown.
# Sized to end well inside the runner's 420 s pod deadline, so teardown runs.
preflight
touch_instrument AAPL.US
QTY=5
TRIES=${F26_TRIES:-10}
WAIT=${F26_WAIT:-15}

nested() { frame "$1" "/v2/orders:by_client_order_id?client_order_id=$2&nested=true"; }
settle() {
  n=40
  while [ "$n" -gt 0 ]; do
    s=$(order_status "$1")
    case "$s" in filled | canceled | expired | rejected) echo "$s"; return 0 ;; esac
    sleep 0.5; n=$((n - 1))
  done
  echo "${s:-none}"
}
close_and_wait() {
  core POST /positions/AAPL.US/cancel-orders
  sleep 1
  t=3
  while [ "$t" -gt 0 ]; do
    broker /v2/positions/AAPL
    [ "$code" = 404 ] && return 0
    core POST /positions/AAPL.US/close '{}'
    case "$code" in 2*) break ;; esac
    sleep 2; t=$((t - 1))
  done
  wait_gone AAPL 30
}

got=""; i=0
while [ "$i" -lt "$TRIES" ]; do
  i=$((i + 1))
  quote AAPL
  [ -n "$bid" ] || { fail "attempt $i: no quote"; break; }
  tp=$(px "$bid * 1.10"); sl=$(px "$bid * 0.90")
  k=$(coid); used "$k"
  core POST /orders "{\"client_order_id\":\"$k\",\"instrument_id\":\"AAPL.US\",\"side\":\"buy\",\"order_type\":\"limit\",\"limit_price\":\"$bid\",\"order_class\":\"bracket\",\"qty\":\"$QTY\",\"time_in_force\":\"day\",\"take_profit\":{\"limit_price\":\"$tp\"},\"stop_loss\":{\"stop_price\":\"$sl\"},\"strategy_id\":\"paper-run\"}"
  if [ "$code" = 422 ] && grep -q '"marketable"' /tmp/body; then
    # The bid moved between our quote and core-api's: the limit now meets
    # the ask, which core-api refuses. Nothing was sent; quote again.
    echo "attempt $i: the bid moved and the limit became marketable; nothing sent"
    continue
  fi
  if [ "$code" != 202 ]; then fail "attempt $i: the bracket was not placed (HTTP $code)"; break; fi
  w=0; s=""
  while [ "$w" -lt "$WAIT" ]; do
    s=$(order_status "$k")
    case "$s" in partially_filled | filled) break ;; esac
    sleep 1; w=$((w + 1))
  done
  case "$s" in
    partially_filled)
      echo "attempt $i: PARTIAL after ${w}s"
      nested f26-partial "$k"
      core GET '/positions/protection?fresh=1'
      core POST /positions/AAPL.US/cancel-orders
      echo "cancel-orders answered HTTP $code"
      settled=$(settle "$k")
      echo "parent settled: $settled"
      sleep 3
      nested f26-after-cancel "$k"
      frame f26-open-orders '/v2/orders?status=open&nested=true&symbols=AAPL'
      frame f26-all-orders '/v2/orders?status=all&symbols=AAPL&limit=6&direction=desc'
      frame f26-position /v2/positions/AAPL
      core GET '/positions/protection?fresh=1'
      echo "waiting 65 s, past one protective sweep"
      sleep 65
      nested f26-after-sweep "$k"
      frame f26-all-after-sweep '/v2/orders?status=all&symbols=AAPL&limit=8&direction=desc'
      core GET '/positions/protection?fresh=1'
      got=$settled
      break
      ;;
    filled)
      echo "attempt $i: filled in full; closing and trying again"
      close_and_wait
      ;;
    *)
      echo "attempt $i: no fill in ${WAIT}s (status ${s:-none}); cancelling"
      core POST /positions/AAPL.US/cancel-orders
      settle "$k" >/dev/null
      broker /v2/positions/AAPL
      [ "$code" = 200 ] && close_and_wait
      ;;
  esac
done
if [ "$got" = filled ]; then
  # The remainder filled before the cancel landed: the entry completed, and
  # the cancel then met its legs (seen 2026-10-15, run 38749340707).
  echo "OUTCOME raced: the entry filled before the cancel took effect"
elif [ -n "$got" ]; then
  echo "OUTCOME measured: the parent settled $got"
else
  echo "OUTCOME no partial in $i attempts (paper partials are random)"
fi
rc=0
finish || rc=$?
broker '/v2/orders?status=all&symbols=AAPL&limit=20&direction=desc'
live=$(grep -oE '"status":"(new|accepted|held|pending_new|partially_filled|pending_cancel|pending_replace|accepted_for_bidding)"' /tmp/body | wc -l)
echo "AAPL orders still live at the broker after teardown, held included: $live"
[ "$live" -eq 0 ] || frame f26-left '/v2/orders?status=all&symbols=AAPL&limit=20&direction=desc'
exit $rc
