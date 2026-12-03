# W13 (#342): is SOXX's 1m bar stream live beside SOXL's? Read-only: core-api's
# /marketdata/feeds (each instrument's latest trade and bar in md_bars_1m).
# paper-run-deadline: 60
NEEDS_OPEN=0
core GET "/marketdata/feeds"
expect 200 "marketdata feeds"
echo "== SOXX and SOXL rows"
tr '{' '\n' < /tmp/body | grep -E '"SOX[XL]\.US"' | head -c 2000; echo
expect_body '"SOXX.US"' "SOXX.US has a feed row"
