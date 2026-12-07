# Sunday evening after the 2026-12-06 deploys: is the watch ticking, and
# what do the market markers and the board read? Read-only GETs.
# paper-run-deadline: 60
core GET "/watch/board"
expect 200 "board"
python3 - <<'PY' 2>/dev/null || { echo "== board raw"; head -c 3000 /tmp/body; echo; }
import json,time
d=json.load(open('/tmp/body'))
b=d.get('board') or {}
print('updated_at_ns', d.get('updated_at_ns'), 'now', time.time_ns(), 'age_s', (time.time_ns()-(d.get('updated_at_ns') or 0))/1e9)
print('heartbeat', json.dumps(d.get('heartbeat'))[:600])
print('phase', b.get('session_phase'), 'as_of', b.get('as_of_ns'))
for r in b.get('rows',[]):
    if r['role'] in ('market','composite','fund') or r['symbol'] in ('NVDA','AMD'):
        print(r['symbol'], r['role'], r.get('last'), r.get('change_pct'), r.get('last_source'), r.get('last_trade_ns'))
PY
core GET "/marketdata/feeds"
expect 200 "feeds"
echo "== feeds"; head -c 2500 /tmp/body; echo
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
