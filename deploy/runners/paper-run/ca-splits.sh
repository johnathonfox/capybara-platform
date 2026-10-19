# Corporate actions for the regular board's top movers, read-only: whether
# today's top rows are reverse splits measured against an unadjusted close.
# Sends no order and needs no flat account.
# paper-run-deadline: 60
NEEDS_OPEN=0
SYMS="AMTD,CAPS,OBAI,FRGT,GP,SLN,IRON"
code=$(curl -sS -m 30 -o /tmp/ca -w '%{http_code}' \
  --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
  --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
  --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
  "$DATA/v1/corporate-actions?symbols=$SYMS&types=reverse_split,forward_split,name_change,worthless_removal&start=2026-10-12&end=2026-10-20&limit=100") || code=000
echo "CA HTTP $code $(cat /tmp/ca)"
code=$(curl -sS -m 30 -o /tmp/snap -w '%{http_code}' \
  --variable %ALPACA_KEY_ID --variable %ALPACA_SECRET_KEY \
  --expand-header 'APCA-API-KEY-ID: {{ALPACA_KEY_ID}}' \
  --expand-header 'APCA-API-SECRET-KEY: {{ALPACA_SECRET_KEY}}' \
  "$DATA/v2/stocks/snapshots?symbols=AMTD,CAPS,FRGT&feed=sip") || code=000
echo "SNAP HTTP $code $(cat /tmp/snap)"
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
