# Dry run: the guards, the flat check and one SIP quote. Sends no order.
NEEDS_OPEN=0
preflight
quote AAPL
core GET /positions
expect 200 "core-api answers the service principal"
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
