# #381: the board's day rolls at 20:00 ET. SOXL's and the composite's
# change and prior close, and the board's market. Read only.
# paper-run-deadline: 120
NEEDS_OPEN=0
core GET "/watch/board" > /dev/null
echo "board HTTP $code"
python3 - <<'PY'
import json
b=json.load(open("/tmp/body"))
board=b.get("board") or {}
print("phase", board.get("session_phase"), "market", json.dumps(board.get("market"))[:200])
for r in board.get("rows",[]):
    if r["symbol"] in ("SOXL","INDEX","NVDA","TER","MU"):
        print(r["symbol"], "last", r.get("last"), "prev_close", r.get("prev_close"), "day", r.get("change_pct"), "5d", r.get("change_5d_pct"), "atr%", r.get("atr_pct"))
PY
echo "RESULT failures=$failures"
