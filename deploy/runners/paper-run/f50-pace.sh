# paper-run-image: idea-scout
# paper-run-secrets: MASSIVE_API_KEY FINNHUB_API_KEY IDEA_ALPACA_KEY_ID IDEA_ALPACA_SECRET_KEY
# paper-run-deadline: 900
# F-50 (2026-12-22): the scan's reads on Massive's free plan with the new
# default pacing (12.5 s), over enough sessions to pass 5 calls if they were
# not spaced. The paper host's own funnel settings.
# Read-only: no core-api token, no database, no order, no model call.
set -eu
start=$(date +%s)
echo "MASSIVE_MIN_INTERVAL_MS=${MASSIVE_MIN_INTERVAL_MS:-unset (the default in the code)}"
RUST_LOG=info IDEA_SWING_SETUPS=base_break,base_breakdown IDEA_SWING_MAX_PER_SETUP=5 idea_scan_dryrun run --from 2026-12-14 --to 2026-12-21
echo "RESULT read-only; nothing was sent ($(( $(date +%s) - start )) s)"
