//! **R-BL4, the second half — core-api runs the backtest itself.**
//!
//! `gate` closed the geometry half by recomputing from the stored spec. This
//! closes the rest, and it does so by *recomputing rather than verifying*.
//!
//! # Why not verify the submitted numbers
//!
//! Verifying a claim means reproducing the run that produced it, and the wire
//! report does not carry the inputs needed to do that: no bar range, no
//! capital, no fee or slippage settings. Worse, the submitter may have run
//! against a local NDJSON file core-api has never seen (`tools/promote --bars`
//! takes a path). There is no honest way to check those numbers.
//!
//! So core-api does not check them. It **runs its own backtest**, over its own
//! bars, with its own config, through the same `backtester::run_backtest`
//! → `spec_engine` interpreter the submitter used — CLAUDE.md's "one
//! interpreter" rule is what makes this comparable at all — and gates on the
//! result. The submitted `backtest` block never influences the verdict.
//!
//! This is the LESSONS rule applied literally: *never trust model-stated
//! numbers; recompute every derived metric and gate on the recomputed value.*
//!
//! # The stored report is rewritten, on purpose
//!
//! `leaderboard::parse_backtest` ranks on `report->'backtest'`. If core-api
//! stored the submitter's block there, a fabricated Sharpe would still rank
//! even with the verdict gated correctly. So the handler replaces `backtest`
//! with core-api's own summary and preserves the submitter's under
//! `claimed_backtest` for audit. **The leaderboard therefore ranks verified
//! numbers with no change to the leaderboard itself.**
//!
//! # It fails closed, and that has an operational cost
//!
//! No bars for the instrument, too few bars, or an unreachable marketdata
//! database all mean core-api *cannot* establish that a strategy passes — so a
//! `Pass` is refused. A fresh deployment with an empty `md_bars_1m` cannot
//! promote anything until it has data. That is deliberate: the alternative is
//! an environment variable that silently disables verification, which is the
//! hole this module exists to close.

use rust_decimal::Decimal;

use promotion::check::{BacktestThresholds, GateConfig, Verdict, Violation};
use promotion::claims::StatedMetrics;
use promotion::report::BacktestSummary;

/// How core-api runs its own backtest. Deliberately **not** read from the
/// submitted report — these are core-api's terms, not the submitter's.
#[derive(Debug, Clone)]
pub struct VerifyConfig {
    /// How far back to pull 1m bars, in nanoseconds.
    pub lookback_ns: i64,
    /// Minimum bars required before a backtest is considered meaningful.
    /// Below this the outcome is `InsufficientBars` rather than a run over a
    /// handful of candles that would produce a meaningless Sharpe.
    pub min_bars: usize,
    pub capital: Decimal,
    pub fee_bps: Decimal,
    pub slippage_bps: Decimal,
    /// Slippage charged on pre-market/after-hours bars, for a spec that asked
    /// to trade there. Never applied to a regular-session spec or to crypto.
    pub extended_slippage_bps: Decimal,
    /// Wall-clock budget for the whole verification (connect + fetch + run).
    /// This sits on a request path, so it must be bounded.
    pub budget_ms: u64,
    /// Which `md_bars_1m.source` to judge against, or `None` for whichever
    /// source covers each minute.
    ///
    /// `None` is safe — `marketdata_store::fetch_bars` collapses a minute
    /// available from several sources to one deterministic row — but it is not
    /// the same as *comparable*. Once a vendor backfill and a live venue feed
    /// both cover an instrument, an unpinned verdict can be computed partly
    /// from Alpaca bars and partly from Coinbase bars, and two specs judged
    /// minutes apart need not have been judged against the same prices. Pin
    /// this (`ALPACA_CRYPTO` = 2, `COINBASE` = 4, `KRAKEN` = 6) when the
    /// leaderboard's numbers have to be comparable across time.
    pub source: Option<i16>,
    /// Friction for a US-EQUITY spec. `fee_bps`/`slippage_bps` above stay the
    /// baseline (calibrated for Alpaca's ~25bps crypto shave); these override it
    /// for equities, which Alpaca trades commission-free. See
    /// `BacktestConfig::equity_fee_bps` for what the single global knob cost.
    pub equity_fee_bps: Decimal,
    pub equity_slippage_bps: Decimal,
    /// The fewest calendar days of stored history, first bar to last, a pass
    /// may rest on (DECISIONS 23, D4). Below it the run still happens and is
    /// recorded, but it does not pass: a stock listed last year would
    /// otherwise get a verdict over a few months, silently, beside lineages
    /// judged over three years.
    ///
    /// 0 here, so the 30-day default window can still pass at all; the
    /// deployment sets 365 beside its 1095-day lookback (base
    /// `kustomization.yaml`), as it sets the lookback itself.
    pub min_history_days: i64,
}

/// The stored history a verdict was judged on: the first and last bar of
/// the window actually fetched (after the session filter), and how many.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistorySpan {
    pub first_ns: i64,
    pub last_ns: i64,
    pub bars: usize,
}

impl HistorySpan {
    const DAY_NS: i64 = 86_400 * 1_000_000_000;

    /// `None` for no bars.
    pub fn of(bars: &[spec_engine::Bar]) -> Option<Self> {
        Some(Self {
            first_ns: bars.first()?.ts_ns,
            last_ns: bars.last()?.ts_ns,
            bars: bars.len(),
        })
    }

    /// Whole calendar days from the first bar to the last.
    pub fn days(&self) -> i64 {
        (self.last_ns - self.first_ns).max(0) / Self::DAY_NS
    }

    /// The `history_span` the stored report carries on every verdict.
    pub fn to_json(&self) -> serde_json::Value {
        let ts = |ns: i64| {
            chrono::DateTime::from_timestamp_nanos(ns)
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };
        serde_json::json!({
            "first_bar": ts(self.first_ns),
            "last_bar": ts(self.last_ns),
            "days": self.days(),
            "bars": self.bars,
        })
    }
}

impl Default for VerifyConfig {
    fn default() -> Self {
        Self {
            // 30 days of 1m bars.
            lookback_ns: 30 * 24 * 60 * 60 * 1_000_000_000i64,
            min_bars: 500,
            capital: Decimal::from(100_000),
            fee_bps: Decimal::ZERO,
            slippage_bps: Decimal::ZERO,
            // Not zero, unlike the regular figure: an extended-session spec is
            // judged on the thinnest books the venue has, and a zero default
            // there would be the flattering answer to the exact objection
            // `F-3` raised.
            extended_slippage_bps: Decimal::from(25),
            budget_ms: 20_000,
            source: None,
            // Alpaca charges no commission on US equities; the residual cost is
            // the spread, which `equity_slippage_bps` carries.
            equity_fee_bps: Decimal::ZERO,
            equity_slippage_bps: Decimal::from(2),
            min_history_days: 0,
        }
    }
}

impl VerifyConfig {
    pub fn from_env() -> Self {
        let d = Self::default();
        Self {
            lookback_ns: common::config::env_parse("PROMOTION_BACKTEST_LOOKBACK_NS", d.lookback_ns),
            min_bars: common::config::env_parse("PROMOTION_BACKTEST_MIN_BARS", d.min_bars),
            capital: common::config::env_parse("PROMOTION_BACKTEST_CAPITAL", d.capital),
            fee_bps: common::config::env_parse("PROMOTION_BACKTEST_FEE_BPS", d.fee_bps),
            slippage_bps: common::config::env_parse(
                "PROMOTION_BACKTEST_SLIPPAGE_BPS",
                d.slippage_bps,
            ),
            extended_slippage_bps: common::config::env_parse(
                "PROMOTION_BACKTEST_EXTENDED_SLIPPAGE_BPS",
                d.extended_slippage_bps,
            ),
            budget_ms: common::config::env_parse("PROMOTION_BACKTEST_BUDGET_MS", d.budget_ms),
            source: common::config::env_parse_opt("PROMOTION_BACKTEST_BAR_SOURCE"),
            equity_fee_bps: common::config::env_parse(
                "PROMOTION_BACKTEST_EQUITY_FEE_BPS",
                d.equity_fee_bps,
            ),
            equity_slippage_bps: common::config::env_parse(
                "PROMOTION_BACKTEST_EQUITY_SLIPPAGE_BPS",
                d.equity_slippage_bps,
            ),
            min_history_days: common::config::env_parse(
                "PROMOTION_MIN_HISTORY_DAYS",
                d.min_history_days,
            ),
        }
    }
}

/// What core-api's own backtest established.
#[derive(Debug, Clone, PartialEq)]
pub enum BacktestOutcome {
    /// A real run happened. `summary` is core-api's own numbers, and
    /// `verdict` folds the backtest threshold gates over them.
    Ran {
        summary: BacktestSummary,
        verdict: Verdict,
        /// The gate's own values, NOT `format!("{v:?}")` text. These are
        /// stored in `report->'violations'` beside the submitter's, which
        /// serde serialises as externally-tagged objects — so anything else
        /// here puts two shapes in one array (`F-4`).
        violations: Vec<Violation>,
        /// The history the run used (D4).
        span: HistorySpan,
        /// The fewest days of it a pass may rest on
        /// ([`VerifyConfig::min_history_days`]).
        required_days: i64,
    },
    /// Fewer than `min_bars` bars available (often zero). **Not a pass.**
    InsufficientBars {
        found: usize,
        required: usize,
        /// What there was, if anything.
        span: Option<HistorySpan>,
    },
    /// The bar fetch or the run itself failed. **Not a pass.**
    Unavailable(String),
}

impl BacktestOutcome {
    /// A short stable code for the refusal body.
    pub fn code(&self) -> &'static str {
        match self {
            BacktestOutcome::Ran { .. } => "backtest_ran",
            BacktestOutcome::InsufficientBars { .. } => "insufficient_bars",
            BacktestOutcome::Unavailable(_) => "backtest_unavailable",
        }
    }

    /// Why this outcome blocked a pass, in the same externally-tagged object
    /// shape a `Violation` serialises to — or `None` for a run, whose reasons
    /// are its own `violations`.
    ///
    /// A non-run is a reason too: "no bars" and "the run failed" both refuse a
    /// `Pass`, and before `F-4` they were pushed into `report->'violations'` as
    /// bare code strings beside object-shaped violations. Same array, three
    /// shapes. This gives them one.
    ///
    /// `Unavailable` reports its stable code and NOT its message: that string
    /// carries whatever the bar fetch or the backtester said, and the stored
    /// report is not the place for internal error text.
    pub fn as_violation_value(&self) -> Option<serde_json::Value> {
        match self {
            BacktestOutcome::Ran { .. } => None,
            BacktestOutcome::InsufficientBars {
                found, required, ..
            } => Some(serde_json::json!({
                "InsufficientBars": { "found": found, "required": required }
            })),
            BacktestOutcome::Unavailable(_) => Some(serde_json::json!({
                "BacktestUnavailable": { "code": self.code() }
            })),
        }
    }

    /// Whether this outcome permits a `Pass`. Only a run whose own gates
    /// passed, over enough history (D4), does — every other variant means
    /// core-api could not establish the claim, which is not the same as the
    /// claim being true.
    pub fn permits_pass(&self) -> bool {
        matches!(
            self,
            BacktestOutcome::Ran {
                verdict: Verdict::Pass,
                ..
            }
        ) && self.history_violation().is_none()
    }

    /// The history this outcome was judged on, if there was any.
    pub fn span(&self) -> Option<&HistorySpan> {
        match self {
            BacktestOutcome::Ran { span, .. } => Some(span),
            BacktestOutcome::InsufficientBars { span, .. } => span.as_ref(),
            BacktestOutcome::Unavailable(_) => None,
        }
    }

    /// A run over less stored history than a pass may rest on (D4), in the
    /// externally-tagged shape of the violations beside it; `None` otherwise.
    /// A run's own reasons are its `violations`; this is the one reason that
    /// is about its input rather than its result.
    pub fn history_violation(&self) -> Option<serde_json::Value> {
        match self {
            BacktestOutcome::Ran {
                span,
                required_days,
                ..
            } if span.days() < *required_days => Some(serde_json::json!({
                "InsufficientHistory": { "days": span.days(), "required": required_days }
            })),
            _ => None,
        }
    }
}

/// Fold core-api's own backtest metrics through the threshold gates. Pure and
/// separately testable — the async fetch is the only part that is not.
///
/// `stated` is the submitter's claim. Its `expected_return_pct` has no
/// geometry counterpart, so this is the only place it can be compared, against
/// the return core-api measured itself (#103).
pub fn judge(
    metrics: &BacktestSummary,
    stated: Option<StatedMetrics>,
    config: &GateConfig,
) -> (Verdict, Vec<Violation>) {
    let thresholds = BacktestThresholds {
        sharpe: metrics.sharpe,
        max_drawdown_pct: metrics.max_drawdown_pct,
        num_trades: metrics.num_trades,
        total_return_pct: metrics.total_return_pct,
    };
    // `fold_backtest_gates` needs a GateReport to fold into; a neutral
    // geometry report isolates the backtest gates, which is what this
    // function is for. The geometry half is `gate::authoritative_verdict`'s
    // job and is already decided by the time this runs.
    let neutral = promotion::check::GateReport {
        recomputed: promotion::geometry::RecomputedMetrics {
            risk_reward: None,
            max_loss_per_position_pct: None,
            gross_exposure_fraction: None,
            max_gross_exposure_cap: Decimal::ZERO,
            daily_loss_kill_pct: Decimal::ZERO,
            max_drawdown_kill_pct: Decimal::ZERO,
            dca_exposure_usd: None,
        },
        stated,
        violations: Vec::new(),
        verdict: Verdict::Pass,
    };
    let folded = promotion::check::fold_backtest_gates(neutral, &thresholds, config);
    let violations = folded
        .violations
        .iter()
        .filter(|v| v.is_enforced())
        .copied()
        .collect();
    (folded.verdict, violations)
}

/// Resolve the single symbol this backtest runs over, using **the
/// backtester's own** `run_inputs` + `resolve_single_symbol` rather than
/// reaching into the spec here.
///
/// That matters: a v0.2 spec keeps its universe inside `kind`, not at the top
/// level, and a DCA body differs again. Re-deriving it here would be a second
/// implementation that could silently disagree with the symbol the run
/// actually uses — the same "one interpreter" reasoning that makes this whole
/// module meaningful.
/// Which bars this spec may be judged on.
///
/// Equities are restricted to the regular session; crypto is not, because it
/// has none. Read from the SPEC'S OWN `universe.asset_class` rather than
/// inferred from the symbol, so a spec always states the class it is judged
/// under. A screen-based universe has no single class to read, so it takes the
/// unrestricted path — no such spec reaches this today (`single_symbol` would
/// already have refused it), and quietly restricting one would be a guess.
fn session_for(spec: &contracts::spec::AnySpec) -> common::session::Session {
    match spec.equity_sessions() {
        Some(s) => common::session::Session::for_equity(s == contracts::spec::Sessions::Extended),
        None => common::session::Session::Any,
    }
}

fn single_symbol(spec: &contracts::spec::AnySpec) -> Option<String> {
    let inputs = backtester::run_inputs(spec);
    backtester::resolve_single_symbol(inputs.universe).ok()
}

/// Connect to the **marketdata** database and run [`recompute`].
///
/// Bars live in a different database from the registry (`MARKETDATA_DB`), so
/// the registry's own pool cannot serve them. The per-call connect mirrors
/// `web-ui::api::bars` and `mcp-server`, and is acceptable at dev scale;
/// a failure to connect is an `Unavailable`, which does **not** permit a pass.
pub async fn recompute_via_env(
    spec: &contracts::spec::AnySpec,
    stated: Option<StatedMetrics>,
    verify: &VerifyConfig,
    gates: &GateConfig,
    now_ns: i64,
) -> BacktestOutcome {
    // Bounded, because this sits on a request path. Found by running the
    // Postgres integration suite with no marketdata reachable: the connect
    // alone took ~30 s per call, so a promotion against a down marketdata
    // database hung rather than failing. A timeout is an `Unavailable`, which
    // still does not permit a pass -- bounding it changes how long the refusal
    // takes, never whether it refuses.
    let budget = std::time::Duration::from_millis(verify.budget_ms);
    match tokio::time::timeout(budget, async {
        let pool = marketdata_store::connect(&marketdata_store::PgConfig::from_env())
            .await
            .map_err(|e| format!("marketdata connect failed: {e}"))?;
        Ok::<_, String>(recompute(&pool, spec, stated, verify, gates, now_ns).await)
    })
    .await
    {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(e)) => BacktestOutcome::Unavailable(e),
        Err(_) => BacktestOutcome::Unavailable(format!(
            "verification exceeded its {} ms budget",
            verify.budget_ms
        )),
    }
}

/// Run core-api's own backtest for `spec` over the last `lookback_ns` of 1m
/// bars, and judge it.
///
/// `now_ns` is passed in rather than read from the clock so the whole thing
/// stays testable and so a caller can pin the window.
pub async fn recompute(
    pool: &sqlx::PgPool,
    spec: &contracts::spec::AnySpec,
    stated: Option<StatedMetrics>,
    verify: &VerifyConfig,
    gates: &GateConfig,
    now_ns: i64,
) -> BacktestOutcome {
    let Some(symbol) = single_symbol(spec) else {
        return BacktestOutcome::Unavailable("spec does not name exactly one symbol".to_string());
    };

    let from_ns = now_ns.saturating_sub(verify.lookback_ns);
    // Equities are judged on REGULAR HOURS ONLY. Alpaca's bars run 04:00-20:00
    // ET and ~59% of an equity's minutes fall outside the session, so an
    // unfiltered verdict is partly earned in thin pre-market books at prices
    // live trading could not have transacted at (F-2). Crypto has no session.
    let session = session_for(spec);
    let bars = match marketdata_store::fetch_bars(
        pool,
        &symbol,
        "1m",
        verify.source,
        session,
        from_ns,
        now_ns,
    )
    .await
    {
        Ok(b) => b,
        Err(e) => {
            // The caller logs a safe kind only; this string never reaches a
            // client body.
            return BacktestOutcome::Unavailable(format!("bar fetch failed: {e}"));
        }
    };
    let span = HistorySpan::of(&bars);
    let Some(span) = span.filter(|_| bars.len() >= verify.min_bars) else {
        return BacktestOutcome::InsufficientBars {
            found: bars.len(),
            required: verify.min_bars,
            span,
        };
    };

    let cfg = backtester::BacktestConfig {
        capital: verify.capital,
        fee_bps: verify.fee_bps,
        slippage_bps: verify.slippage_bps,
        extended_slippage_bps: verify.extended_slippage_bps,
        equity_fee_bps: Some(verify.equity_fee_bps),
        equity_slippage_bps: Some(verify.equity_slippage_bps),
    };
    let report = match backtester::run_backtest(spec, &bars, &cfg) {
        Ok(r) => r,
        Err(e) => return BacktestOutcome::Unavailable(format!("backtest failed: {e}")),
    };

    let summary = BacktestSummary {
        sharpe: report.metrics.sharpe,
        max_drawdown_pct: report.metrics.max_drawdown_pct,
        total_return_pct: report.metrics.total_return_pct,
        num_trades: report.metrics.num_trades,
        // This is the VERIFIED run — core-api re-running the backtest itself
        // rather than trusting the submitter — so its exit tally is the one
        // worth storing.
        exits: promotion::report::ExitCounts {
            stop_loss: report.metrics.exits.stop_loss,
            trailing_stop: report.metrics.exits.trailing_stop,
            take_profit: report.metrics.exits.take_profit,
            time_stop: report.metrics.exits.time_stop,
            signal: report.metrics.exits.signal,
        },
    };
    let (verdict, violations) = judge(&summary, stated, gates);
    BacktestOutcome::Ran {
        summary,
        verdict,
        violations,
        span,
        required_days: verify.min_history_days,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec_with_asset_class(asset_class: &str, symbol: &str) -> contracts::spec::AnySpec {
        contracts::spec::parse_any(&spec_json(asset_class, symbol)).expect("fixture spec parses")
    }

    fn spec_json(asset_class: &str, symbol: &str) -> String {
        format!(
            r#"{{
  "spec_version": "0.1",
  "id": "session-wiring-test",
  "universe": {{ "asset_class": "{asset_class}", "symbols": ["{symbol}"] }},
  "data": ["bars_1m"],
  "signals": [{{ "id": "dip", "type": "zscore_reversion", "lookback_bars": 120, "entry_z": 2.0 }}],
  "entry": {{ "rule": "all_signals", "order_type": "market" }},
  "exit": {{ "stop_loss_pct": 3, "take_profit_pct": 6 }},
  "sizing": {{ "method": "vol_target", "annual_vol_target_pct": 15, "max_position_pct": 10 }},
  "risk": {{ "max_positions": 2, "max_gross_exposure": 0.5, "daily_loss_kill_pct": 2, "max_drawdown_kill_pct": 8 }},
  "schedule": {{ "evaluate": "on_bar_close", "timeframe": "1h" }}
}}"#
        )
    }

    /// The wiring, not the predicate — `common::session` has its own tests.
    /// This is the half that fails silently: pass `Session::Any` for an equity
    /// and the gate happily judges a spec on pre-market bars again, with every
    /// other test still green.
    #[test]
    fn equities_are_judged_on_regular_hours_and_crypto_on_everything() {
        assert_eq!(
            session_for(&spec_with_asset_class("us_equity", "MSFT.US")),
            common::session::Session::UsRegularHours,
        );
        assert_eq!(
            session_for(&spec_with_asset_class("crypto", "BTC-USD.X")),
            common::session::Session::Any,
            "crypto has no session to be outside of; restricting it would drop \
             the majority of a 24/7 instrument's bars",
        );
    }

    fn summary(sharpe: i64, dd: i64, trades: u32) -> BacktestSummary {
        BacktestSummary {
            sharpe: Decimal::from(sharpe),
            max_drawdown_pct: Decimal::from(dd),
            total_return_pct: Decimal::ZERO,
            num_trades: trades,
            exits: Default::default(),
        }
    }

    #[test]
    fn healthy_metrics_pass_the_threshold_gates() {
        let (verdict, violations) = judge(&summary(2, 5, 40), None, &GateConfig::default());
        assert_eq!(verdict, Verdict::Pass);
        assert!(violations.is_empty());
    }

    #[test]
    fn a_drawdown_above_the_ceiling_fails() {
        // Default ceiling is 25%.
        let (verdict, violations) = judge(&summary(2, 90, 40), None, &GateConfig::default());
        assert_eq!(verdict, Verdict::Fail);
        assert!(!violations.is_empty());
    }

    /// #103 at the authoritative gate: core-api compares the submitter's
    /// stated `expected_return_pct` with the return IT measured, and a
    /// contradiction is an enforced violation it stores.
    #[test]
    fn a_stated_return_core_api_did_not_measure_fails_the_judgement() {
        let mut measured = summary(2, 5, 40);
        measured.total_return_pct = Decimal::from(-20);
        let stated = StatedMetrics {
            risk_reward: None,
            expected_return_pct: Some(Decimal::from(40)),
            max_loss_pct: None,
        };

        let (verdict, violations) = judge(&measured, Some(stated), &GateConfig::default());

        assert_eq!(verdict, Verdict::Fail);
        assert!(
            violations.iter().any(|v| matches!(
                v,
                Violation::StatedNeqRecomputed {
                    metric: promotion::check::StatedMetric::ExpectedReturnPct,
                    ..
                }
            )),
            "{violations:?}"
        );
    }

    #[test]
    fn zero_trades_fails() {
        let (verdict, _) = judge(&summary(2, 5, 0), None, &GateConfig::default());
        assert_eq!(verdict, Verdict::Fail);
    }

    /// **The core of R-BL4's second half.** Every outcome except a run whose
    /// own gates passed must refuse a `Pass`. "We could not establish it" is
    /// not "it is true" — the same category error B4-BL6 was about, here on
    /// the promotion path.
    const DAY: i64 = 86_400 * 1_000_000_000;

    /// `days` calendar days of history, first bar to last.
    fn span(days: i64) -> HistorySpan {
        HistorySpan {
            first_ns: 1_700_000_000 * 1_000_000_000,
            last_ns: 1_700_000_000 * 1_000_000_000 + days * DAY,
            bars: 600,
        }
    }

    #[test]
    fn only_a_passing_run_permits_a_pass() {
        assert!(BacktestOutcome::Ran {
            summary: summary(2, 5, 40),
            verdict: Verdict::Pass,
            violations: vec![],
            span: span(400),
            required_days: 365,
        }
        .permits_pass());

        assert!(!BacktestOutcome::Ran {
            summary: summary(2, 90, 40),
            verdict: Verdict::Fail,
            violations: vec![Violation::MaxDrawdownAboveCeiling {
                recomputed: Decimal::from(90),
                ceiling: Decimal::from(25),
                enforce: true,
            }],
            span: span(400),
            required_days: 365,
        }
        .permits_pass());

        assert!(!BacktestOutcome::InsufficientBars {
            found: 0,
            required: 500,
            span: None,
        }
        .permits_pass());

        assert!(!BacktestOutcome::Unavailable("db down".into()).permits_pass());
    }

    /// D4: a run that passed its own gates over less than the required
    /// history is recorded, but does not pass; at or above it, it does.
    #[test]
    fn a_pass_needs_the_required_history() {
        let ran = |days, required_days| BacktestOutcome::Ran {
            summary: summary(2, 5, 40),
            verdict: Verdict::Pass,
            violations: vec![],
            span: span(days),
            required_days,
        };
        assert!(!ran(364, 365).permits_pass());
        assert_eq!(
            ran(364, 365).history_violation(),
            Some(serde_json::json!({"InsufficientHistory": {"days": 364, "required": 365}}))
        );
        assert!(ran(365, 365).permits_pass());
        assert_eq!(ran(365, 365).history_violation(), None);
        // The default enforces nothing: the 30-day default window could
        // never hold a year.
        assert_eq!(VerifyConfig::default().min_history_days, 0);
        assert!(ran(0, VerifyConfig::default().min_history_days).permits_pass());
    }

    /// The span is the window actually fetched: first bar to last, in whole
    /// calendar days, as every verdict records it.
    #[test]
    fn the_span_is_first_bar_to_last_in_whole_days() {
        let bar = |ts_ns| spec_engine::Bar {
            open: Decimal::ONE,
            high: Decimal::ONE,
            low: Decimal::ONE,
            close: Decimal::ONE,
            volume: Decimal::ONE,
            ts_ns,
        };
        assert_eq!(HistorySpan::of(&[]), None);
        let t0 = 1_767_225_600 * 1_000_000_000; // 2026-01-01T00:00:00Z
        let s =
            HistorySpan::of(&[bar(t0), bar(t0 + 60_000_000_000), bar(t0 + 400 * DAY - 1)]).unwrap();
        assert_eq!((s.days(), s.bars), (399, 3));
        assert_eq!(
            s.to_json(),
            serde_json::json!({
                "first_bar": "2026-01-01T00:00:00Z",
                "last_bar": "2027-02-04T23:59:59Z",
                "days": 399,
                "bars": 3,
            })
        );
        let insufficient = BacktestOutcome::InsufficientBars {
            found: 3,
            required: 500,
            span: Some(s),
        };
        assert_eq!(insufficient.span(), Some(&s));
        assert_eq!(BacktestOutcome::Unavailable("x".into()).span(), None);
    }

    #[test]
    fn the_default_lookback_is_thirty_days_of_minute_bars() {
        let d = VerifyConfig::default();
        // 30 d = 2_592_000 s = 2.592e15 ns.
        assert_eq!(d.lookback_ns, 2_592_000_000_000_000);
        // 30d of 1m bars is 43_200; the floor sits well under that but far
        // above "a handful of candles".
        assert!(d.min_bars > 100 && d.min_bars < 43_200);
    }

    /// The gate judges a spec on the bars that spec asked for. Before this,
    /// every equity spec was judged on regular hours whatever it said —
    /// which is fine while `extended` cannot be written, and wrong the moment
    /// it can.
    #[test]
    fn the_gate_reads_the_sessions_the_spec_asked_for() {
        let equity = spec_with_asset_class("us_equity", "AAPL.US");
        assert_eq!(
            session_for(&equity),
            common::session::Session::UsRegularHours
        );

        // Same fixture with the one field added — parsed through the real
        // parser, so the schema has to accept it too.
        let extended = contracts::spec::parse_any(
            &serde_json::to_string(&{
                let mut v: serde_json::Value =
                    serde_json::from_str(&spec_json("us_equity", "AAPL.US")).unwrap();
                v["schedule"]["sessions"] = serde_json::json!("extended");
                v
            })
            .unwrap(),
        )
        .expect("still a valid spec");
        assert_eq!(
            session_for(&extended),
            common::session::Session::UsExtendedHours
        );

        // Crypto is unrestricted whatever it says — it has no session.
        let crypto = spec_with_asset_class("crypto", "BTC-USD.X");
        assert_eq!(session_for(&crypto), common::session::Session::Any);
    }
}
