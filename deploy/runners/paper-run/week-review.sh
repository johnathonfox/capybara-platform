# The week's idea trades, read-only (operator 2026-10-26: "i placed most of
# the orders, even ones i disagree with. lets check on them later in the
# week to see how they do"). The submitted ideas, the broker's orders since
# 10-26 with their bracket legs, every fill since, open positions, the
# account, and the daily-scan switch with the latest scan. Sends nothing,
# cancels nothing.
# paper-run-deadline: 180
NEEDS_OPEN=0
echo "now $(date -u +%FT%TZ)"
dump() { echo "${1}_BEGIN HTTP $code"; cat /tmp/body; echo; echo "${1}_END"; }
core GET '/ideas?status=submitted&limit=100' > /dev/null; dump IDEAS
core GET /settings/idea_daily_scan > /dev/null; dump SETTING
core GET /ideas/scans/latest > /dev/null; dump SCAN
broker '/v2/orders?status=all&after=2026-10-26T00:00:00Z&limit=500&nested=true&direction=asc'; dump ORDERS
broker '/v2/account/activities/FILL?after=2026-10-26T00:00:00Z&page_size=100&direction=asc'; dump FILLS
broker /v2/positions; dump POSITIONS
broker /v2/account; dump ACCOUNT
echo "RESULT read-only; nothing was sent"
exit 0
