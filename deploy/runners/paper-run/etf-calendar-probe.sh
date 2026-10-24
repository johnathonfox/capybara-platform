# paper-run-image: idea-scout
# paper-run-secrets: MASSIVE_API_KEY FINNHUB_API_KEY IDEA_ALPACA_KEY_ID IDEA_ALPACA_SECRET_KEY
# paper-run-deadline: 300
# ETF look-through, slice S1: what Finnhub's earnings calendar answers for an
# ETF's holdings, before holdings' earnings are built on it
# (docs/superpowers/specs/2026-10-24-etf-lookthrough-design.md). Each window
# gives one CALENDAR line (`idea_scan_dryrun calendar`), and the run answers
# three questions:
# 1. Does a 30-day window list everything its two 15-day halves list? If it
#    does not, the scout's lookahead (IDEA_EARNINGS_LOOKAHEAD_DAYS, 14) cannot
#    simply grow.
# 2. Are SOXX's 30 equity holdings listed, the foreign companies listed in the
#    US among them (TSM, SKHY, ASML, TSEM, ASX, UMC, ARM, STM)?
# 3. Does a past window come back, the holdings that reported 10-05 to 10-23?
# The holdings are SOXX's 30 equities as of 2026-10-22
# (crates/context-sources/tests/fixtures/ishares/soxx_holdings_2026-10-24.csv).
# The harness's idea-scout mode needs all four keys declared; only Finnhub is
# read. Read-only: no core-api token, no database, no order.
set -eu
H="AMD NVDA INTC MU AVGO TXN ADI MRVL QCOM KLAC NXPI AMAT MPWR LRCX TSM TER SKHY MCHP ALAB ON CRDO ASML ENTG TSEM MTSI ASX CBRS UMC ARM STM"
set --
for s in $H; do set -- "$@" --symbol "$s"; done
RUST_LOG=warn idea_scan_dryrun calendar --from 2026-10-26 --to 2026-11-24 "$@"
RUST_LOG=warn idea_scan_dryrun calendar --from 2026-10-05 --to 2026-10-23 "$@"
echo "RESULT read-only; nothing was sent"
