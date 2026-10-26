# paper-run-image: idea-scout
# paper-run-secrets: MASSIVE_API_KEY FINNHUB_API_KEY IDEA_ALPACA_KEY_ID IDEA_ALPACA_SECRET_KEY
# paper-run-deadline: 300
# F-47 on the first F-44 D live scan day (2026-10-26): the five scan ideas
# posted at 08:30 ET were judged on a calendar capped at 1,500 rows (all five
# read EarningsUnknown). This asks the fixed calendar (deployed 14:01Z) when
# each reports, over the scan's window (session 10-23 + 14 days) and the
# context's (10-26 + 14), whole and in halves. Read-only: Finnhub only.
set -eu
RUST_LOG=warn idea_scan_dryrun calendar --from 2026-10-23 --to 2026-11-09 \
  --symbol VG --symbol PHM --symbol CBRE --symbol AMT --symbol HWM
echo "RESULT read-only; nothing was sent"
