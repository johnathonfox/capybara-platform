# W8 (#348): the print counts through core-api, and the feed's health beside
# them (SOXL's and SOXX's trade flow, which share the socket). Read-only.
# paper-run-deadline: 60
NEEDS_OPEN=0
core GET "/watch/prints"
expect 200 "watch prints"
cp /tmp/body /tmp/prints.json
echo "== header"
tr -d '\n' < /tmp/prints.json | sed 's/"symbols":.*//' | head -c 600; echo
echo "== symbols counted: $(grep -o '"symbol":"[A-Z]*"' /tmp/prints.json | wc -l)"
echo "== per symbol (trades, volume, off-exchange volume, blocks)"
tr '{' '\n' < /tmp/prints.json | grep '"trades"' | sed -E 's/.*"symbol":"([A-Z]+)".*"trades":([0-9]+),"volume":"?([0-9.]+)"?,"off_exchange_trades":([0-9]+),"off_exchange_volume":"?([0-9.]+)"?,"blocks":([0-9]+).*/\1 trades=\2 vol=\3 off_vol=\5 blocks=\6/' | head -40
core GET "/marketdata/feeds"
echo "== SOXL and SOXX feed rows"
tr '{' '\n' < /tmp/body | grep -E '"SOX[LX]\.US"' | head -c 1500; echo
