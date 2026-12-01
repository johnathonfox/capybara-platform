# Massive users since the plan dropped to free: the idea scan's recent runs
# and the scanner's last passes. Read-only.
# paper-run-deadline: 60
NEEDS_OPEN=0
core GET "/ideas/runs?limit=6"
echo "== idea runs HTTP $code"; head -c 6000 /tmp/body; echo
for w in premarket open eod; do
  core GET "/scanner/$w"
  echo "== scanner $w HTTP $code"; head -c 1200 /tmp/body; echo
done
