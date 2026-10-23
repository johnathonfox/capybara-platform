# Every trade idea the paper host has, read-only (operator note 2026-10-20:
# "i haven't seen the committee actually approve any trades"). Prints
# core-api's own idea rows (status, the committee's or the gate's reason,
# the gate report), the day's budget and the latest scan, for counting
# outside the pod. Sends nothing and needs no flat account.
NEEDS_OPEN=0
echo "now $(date -u +%FT%TZ)"
core GET '/ideas?limit=500' > /dev/null
echo "== ideas HTTP $code bytes $(wc -c < /tmp/body)"
echo "IDEAS_BODY_BEGIN"
cat /tmp/body; echo
echo "IDEAS_BODY_END"
core GET /ideas/budget
core GET /ideas/scans/latest
echo "RESULT read-only; nothing was sent"
exit 0
