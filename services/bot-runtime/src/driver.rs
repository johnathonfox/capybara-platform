//! The per-closed-bar orchestration: refresh positions+equity FIRST (so
//! `EvalCtx` reflects broker truth before the interpreter reconciles — the
//! same ordering `tools/backtester/src/engine.rs` uses: resolve state before
//! building ctx), build `EvalCtx`, drive `engine.on_bar`, translate each
//! `Intent` and submit it. A `Halt` additionally expands into one
//! `Exit{symbol}` action PER SYMBOL IN THE SPEC'S `Universe::Static` SET
//! (`all_symbols`, known at boot — NOT just the currently-open positions:
//! a symbol can carry a resting unfilled order with no filled position yet,
//! and that resting order still needs symbol-scoped cancellation) before the
//! `Halt` marker itself, then latches `*halted` so no further bar is
//! evaluated (the process stays up and observable — the design doc's "stop
//! submitting further orders"). Each `Exit{symbol}` action closes AND
//! symbol-scope-cancels that one instrument only — there is no account-wide
//! cancel anywhere in this driver (coordinator-rejected design).

use rust_decimal::Decimal;

use spec_engine::{Bar, EvalCtx, Intent, StrategyEngine};

use crate::bars::{in_universe, proto_to_bar};
use crate::core_api_client::CoreApiClient;
use crate::registry_client::RegistryClient;
use crate::sink::{intent_to_action, OrderAction, OrderSink, Protection};
use crate::spec_boot::SpecInputs;
use crate::state::PeakTracker;

/// Latches the once-per-process running-version report (R-BL5 slice 4).
///
/// Reported only on SUCCESS: a failed report leaves the latch open so the next
/// bar retries it. core-api is idempotent on this call, so a duplicate report
/// is harmless, while a dropped one silently loses a handover — and a lost
/// handover is invisible in the resulting P&L, which is why the failure mode is
/// biased this way.
pub struct FirstBarReport {
    strategy_id: String,
    version: i32,
    reported: bool,
}

impl FirstBarReport {
    pub fn new(strategy_id: String, version: i32) -> Self {
        Self {
            strategy_id,
            version,
            reported: false,
        }
    }

    pub fn is_reported(&self) -> bool {
        self.reported
    }
}

/// Report the booted version and what is held, marked at THIS bar's close.
///
/// The mark is the first bar close the new spec sees — the same input the spec
/// itself acts on, so no gap is attributed to whichever version happened to be
/// booting. Called after positions are read and BEFORE any intent is submitted,
/// so the mark reflects what was held going into the new version's first
/// decision rather than after it.
async fn report_first_bar<R: RegistryClient>(
    state: &mut FirstBarReport,
    reporter: &R,
    bar: &Bar,
    positions: &[spec_engine::Position],
) {
    if state.reported {
        return;
    }
    let marks: Vec<(String, Decimal, Decimal)> = positions
        .iter()
        .map(|p| (p.symbol.clone(), p.qty, bar.close))
        .collect();
    match reporter
        .report_running_version(&state.strategy_id, state.version, bar.ts_ns, &marks)
        .await
    {
        Ok(()) => state.reported = true,
        Err(e) => {
            // Warn and keep trading: core-api being briefly unreachable is an
            // accounting gap to retry, not a reason to stop deciding.
            tracing::warn!(error = %e, "running-version report failed; retrying next bar");
            metrics::counter!("bot_running_version_report_errors_total").increment(1);
        }
    }
}

/// One closed timeframe-bar's evaluation. A broker-truth read failure logs +
/// meters and skips this bar's evaluation entirely (no decision on
/// stale/absent truth) rather than trading blind. `all_symbols` is the
/// spec's full `Universe::Static` symbol set (known at boot,
/// one-spec-per-process) — used ONLY to expand a `Halt` into a per-symbol
/// close+cancel; the interpreter itself still evaluates one `symbol` per call.
#[allow(clippy::too_many_arguments)]
// every parameter is an independent, already-minimal input (engine/client/sink/peak + 6 per-bar values); bundling them into a struct would just move the same 10 fields one level down for no clarity gain, and would ripple into every call site (run_consumer_loop + 3 tests) for no behavioral benefit.
/// Whether an intent that OPENS or ADDS to a position may be acted on for a
/// bar opening at `ts_ns`.
///
/// Extended-sessions strategies act on pre-market and after-hours bars, and
/// out there nothing can guard a new position: Alpaca refuses bracket, OCO,
/// stop and stop_limit with `extended_hours`, and a stop resting from the
/// regular session does not trigger on extended-hours prints. Principle #6
/// says every bot position is guarded by broker-held orders and never by a
/// mental stop, so the entry simply does not happen — the bar is still
/// evaluated, indicators still advance, and EXITS still fire, which is the
/// half of extended-hours trading that reduces risk rather than creating it.
///
/// Crypto (`None` sessions) and regular-session equities are unaffected: their
/// bars are only ever in-session to begin with.
///
/// Design: `docs/superpowers/specs/2026-08-16-extended-hours-execution-design.md`.
/// How far behind `now` a closed bucket may be and still be acted on.
///
/// A bucket is only emitted when a LATER bar arrives, so at evaluation time a
/// perfectly healthy live bucket is already about **two** widths old measured
/// from its open. Three widths leaves room for delivery latency without
/// admitting a bucket from a previous session.
///
/// Floored, because three widths of a 1m timeframe is three minutes and an
/// ordinary consumer hiccup would start discarding live bars.
fn trade_deadline_ns(timeframe: contracts::spec::Timeframe) -> i64 {
    const FLOOR_NS: i64 = 10 * 60 * 1_000_000_000;
    (spec_engine::timeframe::bucket_width_ns(timeframe) * 3).max(FLOOR_NS)
}

/// Whether a closed bucket is too old to trade on.
///
/// **The defect this exists for.** `bus::Consumer` sets
/// `auto.offset.reset = "earliest"`, so a newly activated strategy — or any
/// runner that restarts or rolls — gets a fresh consumer group and replays the
/// topic's entire retained history through the LIVE order path. Observed
/// 2026-08-19: activating `soxl-long-only` replayed ~36 hours of buckets in
/// under a minute and submitted an entry at 20:10 ET, four hours after the
/// close. Only Alpaca's bracket rule stopped it — the stale bar's price made
/// `stop_loss.stop_price` invalid against a live `base_price`. Our own risk
/// engine passed it, so a slightly different stale price would have opened a
/// real position on a signal from the previous session.
///
/// The session gate does not and should not catch this: `may_open_position`
/// constrains only `Extended` specs, on the sound assumption that a `regular`
/// spec sees only in-session bars. That assumption held. The bar WAS
/// in-session; the submission was hours late. Bar age is a different question
/// from bar session, and needs its own answer.
///
/// Deliberately measured against wall-clock `now` rather than the previous
/// bar, so a gap of any shape — overnight, weekend, holiday, an outage — is
/// covered by one rule.
fn is_stale(bar_ts_ns: i64, now_ns: i64, timeframe: contracts::spec::Timeframe) -> bool {
    now_ns.saturating_sub(bar_ts_ns) > trade_deadline_ns(timeframe)
}

fn may_open_position(sessions: Option<contracts::spec::Sessions>, ts_ns: i64) -> bool {
    match sessions {
        Some(contracts::spec::Sessions::Extended) => common::session::is_us_regular_hours(ts_ns),
        _ => true,
    }
}

// One more independent scalar of the bar being evaluated (the spec's own
// sessions). Bundling these would move the same fields one level down for no
// clarity gain — the same judgement `sink::build_entry_body` records.
#[allow(clippy::too_many_arguments)]
pub async fn on_closed_bar<C: CoreApiClient, S: OrderSink, R: RegistryClient>(
    engine: &mut StrategyEngine,
    client: &C,
    sink: &mut S,
    peak: &mut PeakTracker,
    symbol: &str,
    all_symbols: &[String],
    bar: &Bar,
    stop_loss_pct: Option<Decimal>,
    take_profit_pct: Option<Decimal>,
    // Decided once at boot from the spec's asset class; see
    // `spec_boot::crypto_protection`.
    protection: Protection,
    // The spec's own sessions, so the entry guard below reads what the
    // strategy asked for rather than inferring it.
    sessions: Option<contracts::spec::Sessions>,
    halted: &mut bool,
    // `None` in file mode, where there is no version to report.
    first_bar: Option<(&mut FirstBarReport, &R)>,
) {
    if *halted {
        return;
    }

    let positions = match client.get_positions().await {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(error = %e, "get_positions failed; skipping bar");
            metrics::counter!("bot_positions_read_errors_total").increment(1);
            return;
        }
    };

    // Before any intent is submitted, so the mark is what was held going INTO
    // the new version's first decision. A bar whose position read failed is
    // skipped above, so this never reports a mark against unknown holdings.
    if let Some((state, reporter)) = first_bar {
        report_first_bar(state, reporter, bar, &positions).await;
    }
    let equity_snap = match client.get_equity().await {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(error = %e, "get_equity failed; skipping bar");
            metrics::counter!("bot_equity_read_errors_total").increment(1);
            return;
        }
    };
    let peak_equity = peak.observe(equity_snap.equity);

    let ctx = EvalCtx {
        positions: &positions,
        equity: equity_snap.equity,
        day_start_equity: equity_snap.last_equity,
        peak_equity,
        news: None,
        funding: None,
    };

    let intents = engine.on_bar(symbol, bar, &ctx);

    for intent in &intents {
        if let Intent::Halt { .. } = intent {
            // Symbol-scoped, per the spec's known-at-boot universe — NOT
            // account-wide, and NOT limited to currently-open positions.
            for s in all_symbols {
                sink.submit(OrderAction::Exit {
                    symbol: s.clone(),
                    // The spec's shape, not a default. A halt is exactly when
                    // an exit must work, and a hardcoded `Attached` would make
                    // every crypto halt close-before-cancel -- which cannot
                    // close anything (R-BL10).
                    protection,
                })
                .await;
            }
            let action = intent_to_action(
                intent,
                bar.close,
                ctx.equity,
                stop_loss_pct,
                take_profit_pct,
                protection,
            );
            sink.submit(action).await;
            *halted = true;
        } else {
            // The entry half of the extended-sessions rule. Dropped loudly,
            // not silently: a strategy whose entries are being declined is
            // something an operator must be able to see in the log, and the
            // count makes it visible in metrics too.
            if matches!(intent, Intent::Enter { .. } | Intent::Buy { .. })
                && !may_open_position(sessions, bar.ts_ns)
            {
                tracing::info!(
                    symbol,
                    ts_ns = bar.ts_ns,
                    "extended session: entry intent declined (no broker-held protection is \
                     available outside regular hours); exits are unaffected"
                );
                metrics::counter!("bot_extended_entries_declined_total").increment(1);
                continue;
            }
            let action = intent_to_action(
                intent,
                bar.close,
                ctx.equity,
                stop_loss_pct,
                take_profit_pct,
                protection,
            );
            sink.submit(action).await;
        }
    }
}

/// Consume `md.bars.1m.v1`, filter to the spec's universe, roll up to the
/// spec's timeframe, and call `on_closed_bar` for each completed bucket.
/// Mirrors `services/gateway/src/ingest.rs`'s loop shape: one bad frame
/// logs, counts, and the loop continues.
#[allow(clippy::too_many_arguments)] // one more independent input (the optional first-bar reporter); bundling would not reduce what the caller must supply.
pub async fn run_consumer_loop<C: CoreApiClient, S: OrderSink, R: RegistryClient>(
    brokers: &str,
    group: &str,
    inputs: SpecInputs,
    engine: &mut StrategyEngine,
    client: &C,
    sink: &mut S,
    // `None` in file mode: no version booted, so nothing to report.
    mut first_bar: Option<(FirstBarReport, R)>,
) -> anyhow::Result<()> {
    let consumer: bus::Consumer<contracts::proto::market::Bar> =
        bus::Consumer::subscribe(brokers, group)?;
    // Equity specs act on the REGULAR SESSION ONLY, matching what the
    // promotion gate judged them on. The live feed carries pre-market and
    // after-hours bars (Alpaca publishes 04:00-20:00 ET), so without this a
    // strategy would decide on bars its backtest never saw — and place orders
    // into books where an equity fill is not assured. Crypto has no session
    // and is unaffected. See `common::session` and backlog `F-2`.
    let session = match inputs.sessions {
        Some(s) => common::session::Session::for_equity(s == contracts::spec::Sessions::Extended),
        None => common::session::Session::Any,
    };
    let mut roller = spec_engine::timeframe::Roller::new(inputs.timeframe);
    let mut peak = PeakTracker::new();
    let mut halted = false;
    // Counts buckets skipped as too old since the last live one, so the
    // replay-to-live transition can be logged once rather than per bar.
    let mut replayed: u64 = 0;

    // Warm the engine BEFORE the first live bar. Without this the indicator
    // starts empty and a long-lookback spec cannot signal for hours or days
    // after any deploy — see `warmup`'s module doc for the measured case.
    // Seeding is best-effort: a failure logs and the runner carries on exactly
    // as it did before, warming from the live feed.
    if let Some(symbol) = inputs.symbols.first() {
        match crate::warmup::seed_engine(
            engine,
            symbol,
            session,
            inputs.timeframe,
            common::time::now_unix_ns(),
        )
        .await
        {
            Some(seeded) => tracing::info!(
                symbol,
                raw_bars = seeded.raw_bars,
                timeframe_bars = seeded.timeframe_bars,
                "warm-up: engine seeded from history"
            ),
            None => tracing::error!(
                symbol,
                "warm-up: engine is COLD; it cannot signal until the live feed \
                 has supplied a full lookback"
            ),
        }
    }

    loop {
        match consumer.recv().await {
            Ok(proto_bar) => {
                if !in_universe(&proto_bar.instrument_id, &inputs.symbols) {
                    metrics::counter!("bot_bars_other_instrument_total").increment(1);
                    continue;
                }
                // Dropped BEFORE the roller, so an out-of-session minute never
                // becomes part of a timeframe bar either. Rolling it in and
                // filtering later would leave pre-market prices inside the
                // OHLC the engine sees.
                if !session.admits(proto_bar.ts_open_ns) {
                    metrics::counter!("bot_bars_outside_session_total").increment(1);
                    continue;
                }
                let bar = match proto_to_bar(&proto_bar) {
                    Ok(b) => b,
                    Err(e) => {
                        tracing::warn!(error = %e, "bar decode failed");
                        metrics::counter!("bot_bar_decode_errors_total").increment(1);
                        continue;
                    }
                };
                // The counter whose ABSENCE made this bot unreadable: with only
                // a drop counter published, "consuming normally, no signal" and
                // "receiving nothing at all" looked identical from outside, and
                // I diagnosed the wrong one.
                metrics::counter!("bot_bars_accepted_total").increment(1);
                if let Some(closed) = roller.push(bar) {
                    metrics::counter!("bot_timeframe_bars_total").increment(1);
                    // Gated HERE rather than inside `on_closed_bar`, because
                    // that function reads positions and equity from core-api
                    // before it evaluates anything: the replay that exposed
                    // this fired two HTTP calls per historical bucket.
                    if is_stale(closed.ts_ns, common::time::now_unix_ns(), inputs.timeframe) {
                        if replayed == 0 {
                            tracing::info!(
                                symbol = %proto_bar.instrument_id,
                                bar_ts_ns = closed.ts_ns,
                                "bar is older than this timeframe permits: warming indicators \
                                 without trading (backlog replay)"
                            );
                        }
                        replayed += 1;
                        metrics::counter!("bot_stale_bars_skipped_total").increment(1);
                        // Fed to the engine so indicators warm, with the same
                        // neutral context warm-up uses — intents discarded, so
                        // nothing reaches the sink.
                        let _ = engine.on_bar(
                            &proto_bar.instrument_id,
                            &closed,
                            &crate::warmup::neutral_ctx(),
                        );
                        continue;
                    }
                    if replayed > 0 {
                        tracing::info!(
                            replayed,
                            "backlog replay complete; trading on live bars from here"
                        );
                        replayed = 0;
                    }
                    let reporter = first_bar.as_mut().map(|(state, client)| (state, &*client));
                    on_closed_bar(
                        engine,
                        client,
                        sink,
                        &mut peak,
                        &proto_bar.instrument_id,
                        &inputs.symbols,
                        &closed,
                        inputs.stop_loss_pct,
                        inputs.take_profit_pct,
                        inputs.protection,
                        inputs.sessions,
                        &mut halted,
                        reporter,
                    )
                    .await;
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "bar recv/decode failed");
                metrics::counter!("bot_bar_recv_errors_total").increment(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use contracts::spec::Timeframe as Tf;

    const MIN_NS: i64 = 60 * 1_000_000_000;

    /// A live bucket is ALREADY about two widths old when it is emitted — it
    /// only closes once a later bar arrives — so the healthy case must pass
    /// comfortably or the gate would discard live trading.
    #[test]
    fn a_freshly_emitted_live_bucket_is_not_stale() {
        let now = 1_000_000 * MIN_NS;
        for (tf, width) in [(Tf::M1, 1), (Tf::M5, 5), (Tf::M15, 15), (Tf::H1, 60)] {
            let emitted_at = now - 2 * width * MIN_NS; // bucket open, two widths back
            assert!(
                !is_stale(emitted_at, now, tf),
                "{tf:?}: a normally-emitted bucket must be tradable"
            );
        }
    }

    /// The observed defect, 2026-08-19: activating `soxl-long-only` replayed a
    /// backlog and submitted an entry at 20:10 ET off a 15m bucket from the
    /// regular session. In-session bar, hours-late submission.
    #[test]
    fn the_soxl_backlog_bucket_is_stale() {
        let bucket_open = 0;
        let four_hours_later = 4 * 60 * MIN_NS;

        assert!(is_stale(bucket_open, four_hours_later, Tf::M15));
    }

    /// Every equity morning: the previous session's last bucket is emitted
    /// when the next session's first bar arrives, ~17 hours later. Acting on
    /// it would trade yesterday's close at today's open.
    #[test]
    fn the_previous_sessions_last_bucket_is_stale_at_the_next_open() {
        let overnight = 17 * 60 * MIN_NS;

        assert!(is_stale(0, overnight, Tf::M15));
        assert!(is_stale(0, overnight, Tf::H1));
    }

    /// Three widths of a 1m timeframe is three minutes; an ordinary consumer
    /// hiccup would then start discarding live bars, so the deadline is
    /// floored.
    #[test]
    fn a_short_timeframe_gets_a_floor_rather_than_three_minutes() {
        assert_eq!(trade_deadline_ns(Tf::M1), 10 * MIN_NS);
        assert!(
            !is_stale(0, 8 * MIN_NS, Tf::M1),
            "8m-old 1m bar is a hiccup"
        );
        assert!(is_stale(0, 11 * MIN_NS, Tf::M1), "11m is past the floor");
    }

    #[test]
    fn the_deadline_is_three_widths_where_that_exceeds_the_floor() {
        assert_eq!(trade_deadline_ns(Tf::M15), 45 * MIN_NS);
        assert_eq!(trade_deadline_ns(Tf::H1), 180 * MIN_NS);
    }

    /// A clock that has gone backwards must not make every bar look fresh
    /// forever; saturating means a future-stamped bar is simply not stale.
    #[test]
    fn a_bar_stamped_in_the_future_is_not_stale() {
        assert!(!is_stale(100 * MIN_NS, 0, Tf::M15));
    }

    use super::*;
    use crate::core_api_client::CoreApiError;
    use crate::sink::RecordingSink;
    use contracts::spec::{
        AnySpec, DataFeed, Entry, EntryRule, Evaluate, Exit as SpecExit, OrderType, Risk, Schedule,
        Signal as SpecSignal, Sizing, SpecAssetClass, StrategySpec, Timeframe, Universe,
        UniverseStatic,
    };

    use crate::registry_client::RegistryClient;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Clone, PartialEq)]
    struct Report {
        version: i32,
        ts_ns: i64,
        marks: Vec<(String, Decimal, Decimal)>,
    }

    /// Records every `report_running_version` call. `fail_first` makes the
    /// first call fail, so the retry path can be exercised.
    #[derive(Default)]
    struct RecordingReporter {
        reports: Arc<Mutex<Vec<Report>>>,
        fail_first: bool,
        calls: Arc<Mutex<usize>>,
    }

    impl RegistryClient for RecordingReporter {
        async fn active_version(&self, _id: &str) -> Result<Option<i32>, CoreApiError> {
            Ok(None)
        }
        async fn spec_at(&self, _id: &str, _v: i32) -> Result<Option<String>, CoreApiError> {
            Ok(None)
        }
        async fn report_running_version(
            &self,
            _id: &str,
            version: i32,
            ts_ns: i64,
            marks: &[(String, Decimal, Decimal)],
        ) -> Result<(), CoreApiError> {
            let mut n = self.calls.lock().unwrap();
            *n += 1;
            if self.fail_first && *n == 1 {
                return Err(CoreApiError::Status(502, "down".into()));
            }
            self.reports.lock().unwrap().push(Report {
                version,
                ts_ns,
                marks: marks.to_vec(),
            });
            Ok(())
        }

        async fn heartbeat(
            &self,
            _id: &str,
            _running_version: Option<i32>,
            _ts_ns: i64,
        ) -> Result<(), CoreApiError> {
            Ok(())
        }
    }

    fn positions_of(symbol: &str, qty: &str) -> Vec<spec_engine::Position> {
        vec![spec_engine::Position {
            symbol: symbol.into(),
            qty: qty.parse().unwrap(),
            avg_price: Decimal::from(100),
        }]
    }

    fn ts_bar(close: i64, ts_ns: i64) -> Bar {
        let d = Decimal::from(close);
        Bar {
            open: d,
            high: d,
            low: d,
            close: d,
            // Non-zero: a zero-volume bar is now "nothing traded" and
            // fills nothing (backtester's volume gate).
            volume: Decimal::ONE,
            ts_ns,
        }
    }

    /// The report fires ONCE, on the FIRST bar, carrying that bar's close as
    /// the mark. Not at boot: at boot there is no bar yet, and a live quote
    /// would be less reproducible — which matters because the leaderboard
    /// replays this number forever.
    #[tokio::test]
    async fn the_running_version_report_fires_once_with_the_first_bars_close() {
        let reporter = RecordingReporter::default();
        let mut state = FirstBarReport::new("r".into(), 3);

        report_first_bar(
            &mut state,
            &reporter,
            &ts_bar(100, 11),
            &positions_of("X", "2"),
        )
        .await;
        report_first_bar(
            &mut state,
            &reporter,
            &ts_bar(110, 22),
            &positions_of("X", "2"),
        )
        .await;

        let reports = reporter.reports.lock().unwrap();
        assert_eq!(
            reports.len(),
            1,
            "exactly one report, on the FIRST bar only"
        );
        assert_eq!(reports[0].version, 3);
        assert_eq!(reports[0].ts_ns, 11, "the first bar's ts, not the second's");
        assert_eq!(
            reports[0].marks,
            vec![("X".to_string(), Decimal::from(2), Decimal::from(100))],
            "marked at the FIRST bar's close"
        );
    }

    /// A failed report does NOT latch: it retries on the next bar, and trading
    /// continues meanwhile. A dropped report silently loses a handover, and a
    /// lost handover is invisible in the resulting P&L.
    #[tokio::test]
    async fn a_failed_report_is_retried_on_the_next_bar() {
        let reporter = RecordingReporter {
            fail_first: true,
            ..Default::default()
        };
        let mut state = FirstBarReport::new("r".into(), 3);

        report_first_bar(
            &mut state,
            &reporter,
            &ts_bar(100, 11),
            &positions_of("X", "2"),
        )
        .await;
        assert!(!state.is_reported(), "a failed report must not latch");

        report_first_bar(
            &mut state,
            &reporter,
            &ts_bar(110, 22),
            &positions_of("X", "2"),
        )
        .await;
        assert!(state.is_reported());

        let reports = reporter.reports.lock().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(
            reports[0].marks[0].2,
            Decimal::from(110),
            "the retry marks at the bar it actually succeeded on"
        );
    }

    /// A flat strategy still reports — with no marks. That updates the running
    /// version, so the NEXT flip compares against the right baseline instead of
    /// treating a stale version as current.
    #[tokio::test]
    async fn a_flat_strategy_still_reports_its_version_with_no_marks() {
        let reporter = RecordingReporter::default();
        let mut state = FirstBarReport::new("r".into(), 5);

        report_first_bar(&mut state, &reporter, &ts_bar(100, 11), &[]).await;

        let reports = reporter.reports.lock().unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].version, 5);
        assert!(reports[0].marks.is_empty());
    }

    /// A daily-loss kill-switch fires immediately: equity is already below
    /// `daily_loss_kill_pct` off `day_start_equity`.
    struct KillSwitchClient;
    impl CoreApiClient for KillSwitchClient {
        async fn submit_order(&self, _: &serde_json::Value) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn close_position(&self, _: &str) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn cancel_orders(&self, _instrument_id: &str) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn get_positions(&self) -> Result<Vec<spec_engine::Position>, CoreApiError> {
            Ok(Vec::new())
        }
        async fn get_equity(&self) -> Result<crate::core_api_client::EquitySnapshot, CoreApiError> {
            Ok(crate::core_api_client::EquitySnapshot {
                equity: Decimal::from(40_000), // floor = 100_000 * 0.5 = 50_000
                last_equity: Decimal::from(100_000),
            })
        }
    }

    fn kill_switch_spec() -> StrategySpec {
        StrategySpec {
            spec_version: "0.1".to_string(),
            id: "halt-test".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string(), "MSFT.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![SpecSignal::SmaCross {
                id: "fs".to_string(),
                fast: 1,
                slow: 2,
            }],
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: SpecExit {
                stop_loss_pct: 5.0,
                take_profit_pct: None,
                trailing_stop_pct: None,
                time_stop_bars: None,
            },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.0,
                daily_loss_kill_pct: 50.0,
                max_drawdown_kill_pct: 50.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                sessions: Default::default(),
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        }
    }

    fn bar(close: i64) -> Bar {
        let d = Decimal::from(close);
        Bar {
            open: d,
            high: d,
            low: d,
            close: d,
            // Non-zero: a zero-volume bar is now "nothing traded" and
            // fills nothing (backtester's volume gate).
            volume: Decimal::ONE,
            ts_ns: 0,
        }
    }

    /// THE symbol-scoping proof for Halt (coordinator review): with a
    /// two-symbol `Universe::Static` spec, a Halt must record one
    /// `Exit{symbol}` per spec symbol (AAPL.US AND MSFT.US, in universe
    /// order), never an account-wide action, followed by the `Halt` marker.
    #[tokio::test]
    async fn halt_records_a_close_and_cancel_per_spec_symbol_not_account_wide() {
        let spec = kill_switch_spec();
        let all_symbols = vec!["AAPL.US".to_string(), "MSFT.US".to_string()];
        let mut engine = StrategyEngine::from_any(&AnySpec::V1(spec)).unwrap();
        let client = KillSwitchClient;
        let mut sink = RecordingSink::default();
        let mut peak = PeakTracker::new();
        let mut halted = false;

        on_closed_bar(
            &mut engine,
            &client,
            &mut sink,
            &mut peak,
            "AAPL.US",
            &all_symbols,
            &bar(100),
            Some(Decimal::from(5)),
            None,
            Protection::Attached,
            None,
            &mut halted,
            None::<(&mut FirstBarReport, &RecordingReporter)>,
        )
        .await;

        assert_eq!(
            sink.actions,
            vec![
                OrderAction::Exit {
                    symbol: "AAPL.US".to_string(),
                    protection: Protection::Attached,
                },
                OrderAction::Exit {
                    symbol: "MSFT.US".to_string(),
                    protection: Protection::Attached,
                },
                OrderAction::Halt {
                    reason: spec_engine::HaltReason::DailyLossKill
                },
            ]
        );
        assert!(halted);
    }

    /// 2026-08-17 is a Monday. 07:00 ET = 11:00 UTC (EDT); 14:00 ET = 18:00 UTC.
    const PRE_MARKET_NS: i64 = 1_786_964_400_000_000_000;
    const REGULAR_NS: i64 = 1_786_989_600_000_000_000;

    /// The entry half of the extended-sessions rule. An extended spec may act
    /// on a pre-market bar — that is what it asked for — but may not OPEN
    /// there, because nothing broker-side can guard the position: the venue
    /// refuses bracket, stop and stop_limit with `extended_hours`, and a stop
    /// resting from the regular session does not trigger on those prints.
    #[test]
    fn an_extended_spec_may_not_open_outside_regular_hours() {
        let ext = Some(contracts::spec::Sessions::Extended);
        assert!(!may_open_position(ext, PRE_MARKET_NS));
        assert!(may_open_position(ext, REGULAR_NS));
    }

    /// Everything that is not an extended spec is untouched — regular equity
    /// specs and crypto alike. Their bars are only ever in-session anyway, and
    /// a rule that quietly changed their behaviour would be a regression
    /// wearing a feature's clothes.
    #[test]
    fn regular_specs_and_crypto_are_unaffected_by_the_entry_rule() {
        for sessions in [Some(contracts::spec::Sessions::Regular), None] {
            assert!(may_open_position(sessions, PRE_MARKET_NS));
            assert!(may_open_position(sessions, REGULAR_NS));
        }
    }
}
