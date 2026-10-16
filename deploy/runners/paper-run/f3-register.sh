# F-3: register soxl-us-c48c's extended copy and put it through core-api's
# gate (operator choice 2026-10-16: "Make SOXL extended"). A REGISTRY write,
# no order: POST /strategies and POST /strategies/{id}/versions/{v}/promotion,
# both core-api's own routes, as the service principal (the registry's writer
# role, as agent-runner registers). Activation stays the operator's step.
#
# The new version is v1's spec byte for byte except `schedule.sessions:
# extended` and a provenance line in `notes` (v1 read 2026-10-16 by
# devbox-diagnostics bots=yes, run 38831442810). An active extended spec that
# covers SOXL.US is what authorizes a bot's out-of-hours SOXL orders
# (`strategy_registry::db::active_extended_sessions_covering`), which `f3`
# then drives.
#
# The promotion report restates v1's geometry, which `sessions` does not
# change; core-api recomputes it, refuses a mismatch, and runs its OWN
# backtest over the extended tape before deciding (R-BL4). The submitted
# backtest block is never trusted.
#
# Registers at most once. When a version already says `sessions: extended`,
# it registers nothing and RE-JUDGES that version instead: core-api runs its
# gate again over the backtester it now holds (after the 2026-10-16 fix to
# R7's deferral, `defers_to_the_regular_session`). core-api refuses that
# while the version is the active one (#97).
NEEDS_OPEN=0
ID=soxl-us-c48c

core GET "/strategies/$ID"
# One version per line, then the newest that says sessions: extended.
V=$(sed 's/},{"id"/}\n{"id"/g' /tmp/body | grep -E '"sessions": ?"extended"' \
  | sed -n 's/^\[\{0,1\}{"id":"[a-z0-9-]*","version":\([0-9][0-9]*\).*/\1/p' | head -1)

if [ -z "$V" ]; then
cat > /tmp/spec.json <<'EOF'
{"id": "soxl-us-c48c", "data": ["bars_1d"], "exit": {"stop_loss_pct": 8.0, "time_stop_bars": 5, "take_profit_pct": 16.0}, "name": "SOXL.US daily RSI(2) washout reversion (long-only)", "risk": {"max_positions": 1, "max_gross_exposure": 0.1, "daily_loss_kill_pct": 2.0, "max_drawdown_kill_pct": 10.0}, "entry": {"rule": "all_signals", "order_type": "market"}, "notes": "v2 (2026-10-16): identical to v1 except schedule.sessions: extended, re-versioned by the operator's choice so the bot may act in the pre-market and after-hours sessions (BACKLOG F-3). Not a change of hypothesis. v1's notes follow. Hypothesis changed from v1, which was a 26-bar zscore_reversion on 15m bars with a 4% stop and 10% size. This version is a daily RSI(2) washout on SOXL.US. The schema has no gap-vs-prior-close primitive and no session-VWAP anchor. Rather than mislabel a generic z-score as 'gap below VWAP', this spec drops the VWAP claim and tests the part the harness can encode. A >5% gap-down on a 3x semiconductor ETF almost always drives 2-period RSI deep into oversold on the daily bar. So RSI(2) < 10 is the measurable proxy for a liquidity washout, and the bet is a multi-day snap-back. Direction: long-only. rsi_threshold can only enter oversold, so there is no short leg. On slippage and overnight risk: evaluating on the daily close removes the gap-down-open market-order problem and the opening-range chaos. Holding overnight is now explicit rather than accidental. Gap risk is handled by halving size to 5% and widening the stop to 8%, which sits outside SOXL's typical daily range. A 5-bar time stop prevents drift-lower holds after fundamental gaps. With 1 position at 5%, gross exposure is 0.05, within the 0.1 cap. The nominal per-trade loss is 0.4% of equity at the stop. A gap through the stop could exceed it, but even a 20% adverse gap costs only 1% of equity at this size. Fees of 50 bps per round trip are covered by targeting fewer, larger daily moves.", "sizing": {"method": "fixed_fraction", "position_pct": 5.0}, "signals": [{"id": "rsi2_washout", "type": "rsi_threshold", "period": 2, "exit_above": 60.0, "enter_below": 10.0}], "schedule": {"evaluate": "on_bar_close", "sessions": "extended", "timeframe": "1d"}, "universe": {"symbols": ["SOXL.US"], "asset_class": "us_equity"}, "spec_version": "0.1"}
EOF

core POST /strategies "$(cat /tmp/spec.json)"
expect 201 "registered $ID's extended copy"
[ "$code" = 201 ] || { echo "RESULT failures=$failures"; exit 1; }
V=$(sed -n 's/.*"version":\([0-9][0-9]*\).*/\1/p' /tmp/body)
echo "registered $ID v$V (candidate)"
else
  echo "$ID v$V already says sessions: extended; nothing registered, re-judging it"
fi

cat > /tmp/report.json <<'EOF'
{"spec_id": "soxl-us-c48c", "version": __VERSION__, "verdict": "Pass", "stated": {"risk_reward": "2", "max_loss_pct": "0.4"}, "recomputed": {"risk_reward": "2", "dca_exposure_usd": null, "daily_loss_kill_pct": "2", "max_drawdown_kill_pct": "10", "max_gross_exposure_cap": "0.1", "gross_exposure_fraction": "0.05", "max_loss_per_position_pct": "0.40"}, "backtest": {"exits": {"signal": 17, "stop_loss": 15, "time_stop": 0, "take_profit": 8, "trailing_stop": 0}, "sharpe": "0.2048581247061461921889442323", "num_trades": 40, "max_drawdown_pct": "3.3377258697018816791084077100", "total_return_pct": "1.7306223699453431763291200"}, "violations": []}
EOF
sed -i "s/__VERSION__/$V/" /tmp/report.json

core POST "/strategies/$ID/versions/$V/promotion" "$(cat /tmp/report.json)"
case "$code" in
  2*) pass "core-api judged v$V (HTTP $code)" ;;
  *) fail "the promotion was not judged (HTTP $code)" ;;
esac
# The verdict and violations are in the promotion's answer above; the stored
# versions (with v$V's status) and its promotion row follow, for the record.
core GET "/strategies/$ID"
core GET "/strategies/$ID/promotions"
echo "RESULT failures=$failures"
[ "$failures" -eq 0 ]
