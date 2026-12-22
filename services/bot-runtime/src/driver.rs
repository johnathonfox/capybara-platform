//! The per-closed-bar orchestration: refresh this strategy's working orders,
//! positions and equity FIRST (so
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

use spec_engine::{
    Bar, EntryBlock, EntryLimit, EvalCtx, Intent, Position, SignalReading, StrategyEngine,
};

use crate::bars::{in_universe, proto_to_bar};
use crate::core_api_client::{CoreApiClient, OwnWorkingOrder};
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
    /// #86: whether this version's stored kill-switch state has been read.
    risk_loaded: bool,
    /// The highest peak core-api is known to hold, so only a RISE is reported.
    persisted_peak: Option<Decimal>,
    /// A halt whose report failed, retried on the next bar.
    halt_pending: Option<(i64, String)>,
}

impl FirstBarReport {
    pub fn new(strategy_id: String, version: i32) -> Self {
        Self {
            strategy_id,
            version,
            reported: false,
            risk_loaded: false,
            persisted_peak: None,
            halt_pending: None,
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

/// Report a pending halt (#86). A failure keeps it pending for the next bar.
async fn flush_halt<R: RegistryClient>(state: &mut FirstBarReport, reporter: &R) {
    let Some((ts_ns, reason)) = state.halt_pending.clone() else {
        return;
    };
    match reporter
        .record_halt(&state.strategy_id, state.version, ts_ns, &reason)
        .await
    {
        Ok(()) => state.halt_pending = None,
        Err(e) => {
            tracing::warn!(error = %e, "halt report failed; retrying next bar");
            metrics::counter!("bot_risk_state_write_errors_total").increment(1);
        }
    }
}

/// How old the bar that CLOSED a bucket may be before that bucket counts as
/// backlog. Long enough for an ordinary consumer hiccup, far shorter than any
/// replay of retained history.
const BACKLOG_DEADLINE_NS: i64 = 10 * 60 * 1_000_000_000;

/// Whether a closed bucket belongs to a BACKLOG replay rather than the live
/// feed, judged by the 1m bar that closed it.
///
/// **The defect this exists for (F-8).** `bus::Consumer` sets
/// `auto.offset.reset = "earliest"`, so a newly activated strategy -- or any
/// runner that restarts or rolls -- gets a fresh consumer group and replays the
/// topic's retained history through the live order path. Observed 2026-08-19:
/// activating `soxl-long-only` replayed ~36 hours of buckets in under a minute
/// and submitted an entry at 20:10 ET, four hours after the close.
///
/// **Why the TRIGGER, not the bucket (#84).** This used to measure the
/// bucket's own age, which also caught the ordinary case: every equity
/// morning the previous session's last bucket is emitted by the new session's
/// first bar, hours after it opened. The backtest acts on exactly that bucket
/// and fills at the next bar's open, so discarding it live dropped trades the
/// gate approved the strategy on (principle 8). What distinguishes a replay is
/// that the bar CLOSING the bucket is old too; a bucket closed by a fresh bar
/// is the newest completed one, whatever gap preceded it.
///
/// Measured against wall-clock `now`; saturating, so a future-stamped bar is
/// simply not a backlog.
fn is_backlog(trigger_ts_ns: i64, now_ns: i64) -> bool {
    now_ns.saturating_sub(trigger_ts_ns) > BACKLOG_DEADLINE_NS
}

/// Admits each 1m bar once, in time order (#87).
///
/// Warm-up seeds history through its last stored minute, and the consumer then
/// resumes from its committed offset -- or, for a new consumer group, from the
/// start of retention -- and delivers those minutes again. Rolled a second
/// time, a repeated minute becomes a duplicate bucket in the indicators, which
/// the backtest never sees. Bars arrive ordered per instrument (the topic is
/// keyed by instrument), so a high-water mark is enough.
#[derive(Debug, Default)]
struct BarGate {
    through_ns: Option<i64>,
}

impl BarGate {
    /// Everything at or before `ts_ns` is already accounted for.
    fn seed_through(&mut self, ts_ns: i64) {
        self.through_ns = Some(self.through_ns.map_or(ts_ns, |t| t.max(ts_ns)));
    }

    /// Whether this minute is new; records it if so.
    fn admit(&mut self, ts_ns: i64) -> bool {
        if self.through_ns.is_some_and(|t| ts_ns <= t) {
            return false;
        }
        self.through_ns = Some(ts_ns);
        true
    }
}

/// A 1m bar is published only once its minute has ended.
const MINUTE_NS: i64 = 60 * 1_000_000_000;

/// Whether the 1m bar that closed a bucket had ENDED before this runner booted
/// (F-40). It could then have been published, and the bucket decided, while
/// the previous runner was still up, so deciding it here could repeat an
/// order. A minute that ended after boot reached no earlier runner.
fn ended_before_boot(trigger_ts_ns: i64, boot_ns: i64) -> bool {
    trigger_ts_ns.saturating_add(MINUTE_NS) <= boot_ns
}

/// What one in-session minute did, as the live loop acts on it.
#[derive(Debug, PartialEq)]
enum Step {
    /// A minute warm-up already seeded, or a redelivered one (#87).
    Duplicate,
    /// The minute joined the bucket being built.
    Building,
    /// A bucket closed, for the indicators only.
    Warm(Bar, WarmOnly),
    /// A bucket closed, to decide live.
    Decide(Bar),
}

/// Why a closed bucket goes to the indicators only.
#[derive(Debug, Clone, Copy, PartialEq)]
enum WarmOnly {
    /// It was closed by a minute from a backlog replay (F-8).
    Backlog,
    /// It is the ended bucket warm-up handed over, closed by a minute that
    /// ended before boot: the previous runner's to decide (F-40).
    BeforeBoot,
}

/// The live loop's bucket bookkeeping, apart from Kafka and core-api, so a
/// restart can be replayed in a test (F-40).
struct Buckets {
    roller: spec_engine::timeframe::Roller,
    gate: BarGate,
    boot_ns: i64,
    /// The roller holds the newest stored bucket, which had ENDED by boot with
    /// no later minute stored: its decision is owed, and the first bucket the
    /// roller closes is that one (`warmup::SeedSplit::newest_ended`).
    owed: bool,
}

impl Buckets {
    fn minute(&mut self, bar: Bar, now_ns: i64) -> Step {
        if !self.gate.admit(bar.ts_ns) {
            return Step::Duplicate;
        }
        let Some(closed) = self.roller.push(bar) else {
            return Step::Building;
        };
        // Both judged by the 1m bar that CLOSED the bucket, not the bucket
        // (#84): a daily bucket is closed by the next session's first minute.
        if std::mem::take(&mut self.owed) && ended_before_boot(bar.ts_ns, self.boot_ns) {
            return Step::Warm(closed, WarmOnly::BeforeBoot);
        }
        if is_backlog(bar.ts_ns, now_ns) {
            return Step::Warm(closed, WarmOnly::Backlog);
        }
        Step::Decide(closed)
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
    // When an order produced by this bar would be SUBMITTED. Passed in rather
    // than read from the clock in here, for two reasons: the shape it decides
    // (`sink::entry_protection`) must be reproducible in a test that does not
    // depend on what time the suite runs, and the live loop already knows this
    // value. It is wall clock, NOT `bar.ts_ns` -- see `entry_protection`.
    submit_ts_ns: i64,
    halted: &mut bool,
    // `None` in file mode, where there is no version to report.
    mut first_bar: Option<(&mut FirstBarReport, &R)>,
) {
    // Stopping -- SIGTERM or a version flip -- means the drain is waiting on
    // the units already running. A bar that closes now must not start another
    // on the version that is going away (#107): the drain would wait on it,
    // or, past its deadline, exit through the middle of it. Anything held
    // keeps its broker-side protection, and the next process decides afresh.
    if common::shutdown::is_stopping() {
        metrics::counter!("bot_bars_skipped_stopping_total").increment(1);
        return;
    }
    if *halted {
        // A halt whose report failed is retried while halted, so the NEXT
        // process knows (#86).
        if let Some((state, reporter)) = first_bar.as_mut() {
            flush_halt(state, *reporter).await;
        }
        return;
    }

    // #86: resume the kill switch's peak and halt before this version's first
    // decision. A process used to start from its current equity, so a restart
    // after a drawdown reset the drawdown kill and cleared a halt. Unreadable
    // state skips the bar -- trading on a re-seeded peak is the defect -- the
    // same posture as an unreadable position read below.
    if let Some((state, reporter)) = first_bar.as_mut() {
        if !state.risk_loaded {
            match reporter.risk_state(&state.strategy_id, state.version).await {
                Ok(stored) => {
                    state.risk_loaded = true;
                    if let Some(p) = stored.peak_equity {
                        peak.seed(p);
                        state.persisted_peak = Some(p);
                    }
                    if stored.halted {
                        tracing::error!(
                            strategy_id = %state.strategy_id,
                            version = state.version,
                            "this version was halted by a kill switch; not trading until a \
                             new version is active"
                        );
                        metrics::counter!("bot_resumed_halted_total").increment(1);
                        *halted = true;
                        return;
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "kill-switch state read failed; skipping bar");
                    metrics::counter!("bot_risk_state_read_errors_total").increment(1);
                    return;
                }
            }
        }
    }

    // #154: an entry the broker still holds open is an entry in flight, not a
    // position closed elsewhere; without this the interpreter entered again on
    // every bar a slow entry rested. Read BEFORE positions, the same order the
    // protection sweep reads in (#79): an entry that fills between the two
    // reads then shows up as a position, never as "flat, nothing working" --
    // the one reading that would let it enter twice.
    //
    // Unreadable does NOT skip the bar: exits and management of held positions
    // never depend on it. It reaches the interpreter as unknown (`None`), which
    // enters nothing on a symbol without a position until a read succeeds.
    //
    // Only a signal-based engine reads it, and only a sink that attributes its
    // orders can find its own: an unattributed (health-only) boot places
    // entries nothing can recognise, and DCA's cadence buys are not gated on
    // a pending buy.
    let own_working: Option<Vec<OwnWorkingOrder>> =
        if matches!(engine, StrategyEngine::SignalBased(_)) && !sink.strategy_id().is_empty() {
            match client.get_working_orders(sink.strategy_id()).await {
                Ok(w) => Some(w),
                Err(e) => {
                    tracing::warn!(error = %e,
                        "get_working_orders failed; managing held positions, entering nothing");
                    metrics::counter!("bot_working_orders_read_errors_total").increment(1);
                    None
                }
            }
        } else {
            Some(Vec::new())
        };
    let working_orders: Option<Vec<spec_engine::WorkingOrder>> = own_working
        .as_ref()
        .map(|w| w.iter().map(|o| o.order.clone()).collect());

    // Only the symbols this spec trades (F-51). core-api answers for the whole
    // broker account, and the spec's `max_positions` and `max_gross_exposure`
    // are about the strategy: counting everything else held kept
    // `soxl-us-fa0a` out of all 25 of its entries in two months, over one
    // share of BRZE bought by hand. The backtest the gate judges holds only
    // the strategy's own position (principle 8). Account-wide limits are
    // core-api's risk engine's, on every order, unchanged.
    //
    // By symbol, not by who opened it: the broker nets a symbol to one
    // position, and an exit closes all of it.
    let positions = match client.get_positions().await {
        Ok(mut p) => {
            p.retain(|p| in_universe(&p.symbol, all_symbols));
            p
        }
        Err(e) => {
            tracing::warn!(error = %e, "get_positions failed; skipping bar");
            metrics::counter!("bot_positions_read_errors_total").increment(1);
            return;
        }
    };

    // Before any intent is submitted, so the mark is what was held going INTO
    // the new version's first decision. A bar whose position read failed is
    // skipped above, so this never reports a mark against unknown holdings.
    if let Some((state, reporter)) = first_bar.as_mut() {
        report_first_bar(state, *reporter, bar, &positions).await;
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
    if let Some((state, reporter)) = first_bar.as_mut() {
        if state.persisted_peak.is_none_or(|p| peak_equity > p) {
            match reporter
                .record_peak(&state.strategy_id, state.version, peak_equity)
                .await
            {
                Ok(()) => state.persisted_peak = Some(peak_equity),
                // Retried on the next bar: `persisted_peak` did not move.
                Err(e) => {
                    tracing::warn!(error = %e, "peak equity report failed; retrying next bar");
                    metrics::counter!("bot_risk_state_write_errors_total").increment(1);
                }
            }
        }
    }

    let ctx = EvalCtx {
        positions: &positions,
        working_orders: working_orders.as_deref(),
        equity: equity_snap.equity,
        day_start_equity: equity_snap.last_equity,
        peak_equity,
        news: None,
        funding: None,
    };

    let intents = engine.on_bar(symbol, bar, &ctx);
    // One line per live decision, trade or not: without it "decided not to
    // trade" and "saw nothing" looked the same from outside (2026-10-16, an
    // RSI(2) strategy with no order for a day and nothing to say why).
    let log = decision_log(
        symbol,
        &positions,
        &engine.readings(symbol),
        engine.entry_block(symbol),
        &intents,
    );
    tracing::info!(
        symbol,
        bar_open = %common::time::unix_ns_to_rfc3339(bar.ts_ns),
        close = %bar.close,
        position = %log.position,
        signals = %log.signals,
        decision = %log.decision,
        "bar closed: decision"
    );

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
                submit_ts_ns,
            );
            sink.submit(action).await;
            *halted = true;
            if let (Intent::Halt { reason }, Some((state, reporter))) = (intent, first_bar.as_mut())
            {
                state.halt_pending = Some((submit_ts_ns, format!("{reason:?}")));
                flush_halt(state, *reporter).await;
            }
        } else if let Intent::CancelEntry { symbol, side } = intent {
            // The interpreter only abandons an entry this bar's read listed, so
            // the ids are right here: our own open orders on that symbol's
            // entry side. Never a symbol-scoped cancel -- that would also take
            // another strategy's or a manual order on the instrument.
            let entry_side = side.entry_order_side();
            let client_order_ids: Vec<String> = own_working
                .iter()
                .flatten()
                .filter(|o| o.order.symbol == *symbol && o.order.side == entry_side)
                .map(|o| o.client_order_id.clone())
                .collect();
            sink.submit(OrderAction::CancelEntry {
                symbol: symbol.clone(),
                client_order_ids,
            })
            .await;
        } else {
            let action = intent_to_action(
                intent,
                bar.close,
                ctx.equity,
                stop_loss_pct,
                take_profit_pct,
                protection,
                submit_ts_ns,
            );
            sink.submit(action).await;
        }
    }
}

/// The decision a closed bar produced, as `on_closed_bar` logs it.
#[derive(Debug, PartialEq)]
pub struct DecisionLog {
    /// `flat`, or the held quantity (negative for a short).
    pub position: String,
    /// Each signal: `id: reading -> entry | exit | no signal`, `; `-joined.
    pub signals: String,
    /// `no order` (with why, when an entry signal was blocked), or what the
    /// intents asked for, `, `-joined.
    pub decision: String,
}

/// What `symbol`'s closed bar decided, and why, for the log: the position the
/// decision saw, each signal's reading and verdict, and the intents. Pure, so
/// the wording is tested without a subscriber.
pub fn decision_log(
    symbol: &str,
    positions: &[Position],
    readings: &[SignalReading],
    block: Option<EntryBlock>,
    intents: &[Intent],
) -> DecisionLog {
    let position = positions
        .iter()
        .find(|p| p.symbol == symbol)
        .map_or_else(|| "flat".to_string(), |p| p.qty.normalize().to_string());
    let signals = if readings.is_empty() {
        "none".to_string()
    } else {
        readings
            .iter()
            .map(|r| {
                let verdict = match (r.entry, r.exit) {
                    (true, true) => "entry and exit",
                    (true, false) => "entry",
                    (false, true) => "exit",
                    (false, false) => "no signal",
                };
                format!("{}: {} -> {verdict}", r.id, r.reading)
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let decision = if intents.is_empty() {
        match block {
            None => "no order".to_string(),
            Some(b) => format!(
                "no order: entry blocked, {}",
                match b {
                    EntryBlock::EntryWorking => "our entry is still working",
                    EntryBlock::Grace => "our last entry only just left the book",
                    EntryBlock::WorkingOrdersUnknown => "working orders could not be read",
                    EntryBlock::AtrNotReady => "ATR is not ready",
                    EntryBlock::NoSize => "sizing has no value yet",
                    EntryBlock::Limit(EntryLimit::MaxPositions) => "max_positions reached",
                    EntryBlock::Limit(EntryLimit::MaxGrossExposure) =>
                        "max_gross_exposure would be exceeded",
                }
            ),
        }
    } else {
        intents
            .iter()
            .map(|i| match i {
                Intent::Enter {
                    side,
                    target_fraction,
                    ..
                } => format!(
                    "enter {} at {}% of equity",
                    match side {
                        spec_engine::Side::Long => "long",
                        spec_engine::Side::Short => "short",
                    },
                    (*target_fraction * Decimal::ONE_HUNDRED)
                        .round_dp(2)
                        .normalize()
                ),
                Intent::Exit { reason, .. } => format!("exit ({reason:?})"),
                Intent::Buy { notional, .. } => format!("buy {} notional", notional.normalize()),
                Intent::Halt { reason } => format!("halt ({reason:?})"),
                Intent::CancelEntry { .. } => "cancel the resting entry".to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    DecisionLog {
        position,
        signals,
        decision,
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
    let boot_ns = common::time::now_unix_ns();
    let mut roller = spec_engine::timeframe::Roller::new(inputs.timeframe);
    let mut gate = BarGate::default();
    let mut owed = false;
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
            &mut roller,
            symbol,
            session,
            inputs.timeframe,
            boot_ns,
        )
        .await
        {
            Some(seeded) => {
                if let Some(through) = seeded.through_ns {
                    gate.seed_through(through);
                }
                owed = seeded.newest_ended;
                if owed {
                    tracing::info!(
                        symbol,
                        minutes = seeded.open_minutes,
                        "warm-up: the newest stored bucket has ended but was never decided; \
                         it will be decided when the next minute arrives (F-40)"
                    );
                }
                if seeded.is_cold() {
                    // #255: the fetch worked but found nothing to warm on.
                    // It used to log "seeded" with raw_bars=0 at INFO.
                    tracing::warn!(
                        symbol,
                        raw_bars = seeded.raw_bars,
                        open_bucket_minutes = seeded.open_minutes,
                        "warm-up: no stored history for this symbol in the window; \
                         the engine is COLD and cannot signal until the live feed \
                         has supplied a full lookback"
                    );
                    metrics::counter!("bot_warmup_empty_total").increment(1);
                } else {
                    tracing::info!(
                        symbol,
                        raw_bars = seeded.raw_bars,
                        timeframe_bars = seeded.timeframe_bars,
                        open_bucket_minutes = seeded.open_minutes,
                        "warm-up: engine seeded from history"
                    )
                }
            }
            None => tracing::error!(
                symbol,
                "warm-up: engine is COLD; it cannot signal until the live feed \
                 has supplied a full lookback"
            ),
        }
    }
    let mut buckets = Buckets {
        roller,
        gate,
        boot_ns,
        owed,
    };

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
                // #87: a minute warm-up already seeded, or one redelivered
                // after a restart, must not be rolled into a second copy of
                // its bucket.
                let step = buckets.minute(bar, common::time::now_unix_ns());
                if step == Step::Duplicate {
                    metrics::counter!("bot_bars_duplicate_total").increment(1);
                    continue;
                }
                // The counter whose ABSENCE made this bot unreadable: with only
                // a drop counter published, "consuming normally, no signal" and
                // "receiving nothing at all" looked identical from outside, and
                // I diagnosed the wrong one.
                metrics::counter!("bot_bars_accepted_total").increment(1);
                // Gated in `Buckets::minute` rather than inside
                // `on_closed_bar`, because that function reads positions and
                // equity from core-api before it evaluates anything: the
                // replay that exposed this fired two HTTP calls per historical
                // bucket.
                let closed = match step {
                    Step::Duplicate | Step::Building => continue,
                    Step::Warm(closed, why) => {
                        metrics::counter!("bot_timeframe_bars_total").increment(1);
                        match why {
                            WarmOnly::Backlog => {
                                if replayed == 0 {
                                    tracing::info!(
                                        symbol = %proto_bar.instrument_id,
                                        bar_ts_ns = closed.ts_ns,
                                        "backlog replay: warming indicators without trading"
                                    );
                                }
                                replayed += 1;
                                metrics::counter!("bot_stale_bars_skipped_total").increment(1);
                            }
                            WarmOnly::BeforeBoot => {
                                tracing::info!(
                                    symbol = %proto_bar.instrument_id,
                                    bar_ts_ns = closed.ts_ns,
                                    "the bucket warm-up left undecided was closed by a minute \
                                     from before this runner started, so the previous runner \
                                     may have decided it: warming it without trading (F-40)"
                                );
                                metrics::counter!("bot_owed_bucket_before_boot_total").increment(1);
                            }
                        }
                        // Indicators only (#84): `warm` never touches position
                        // tracking or buy counters, and returns no intents, so
                        // nothing can reach the sink.
                        engine.warm(&proto_bar.instrument_id, &closed);
                        continue;
                    }
                    Step::Decide(closed) => closed,
                };
                metrics::counter!("bot_timeframe_bars_total").increment(1);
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
                    common::time::now_unix_ns(),
                    &mut halted,
                    reporter,
                )
                .await;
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

    const MIN_NS: i64 = 60 * 1_000_000_000;

    // --- which closed buckets are acted on (#84) ---

    /// #84. Every equity morning the previous session's last bucket is emitted
    /// when the next session's first bar arrives. The backtest acts on that
    /// bucket and fills at the next bar's open; judging staleness by the
    /// BUCKET's age made the live bot throw it away -- a trade the gate
    /// approved the strategy on, never taken live. A fresh triggering bar means
    /// this is the newest completed bucket, so it is traded.
    #[test]
    fn a_bucket_closed_by_a_fresh_bar_is_live_however_old_the_bucket() {
        let now = 1_000_000 * MIN_NS;
        let trigger = now - MIN_NS; // this morning's first 1m bar
        assert!(!is_backlog(trigger, now));
    }

    /// The defect F-8 exists for (2026-08-19): activating `soxl-long-only`
    /// replayed ~36 hours of retained bars through the live path. Every bucket
    /// in that replay is closed by a bar that is itself hours old.
    #[test]
    fn a_bucket_closed_during_a_backlog_replay_is_not_traded() {
        let now = 1_000_000 * MIN_NS;
        assert!(is_backlog(now - 4 * 60 * MIN_NS, now));
    }

    /// An ordinary consumer hiccup must not discard live buckets.
    #[test]
    fn the_backlog_deadline_tolerates_a_consumer_hiccup() {
        let now = 1_000_000 * MIN_NS;
        assert!(!is_backlog(now - 8 * MIN_NS, now), "8m is a hiccup");
        assert!(is_backlog(now - 11 * MIN_NS, now), "11m is a backlog");
    }

    /// A clock that has gone backwards must not make every bar a backlog.
    #[test]
    fn a_trigger_stamped_in_the_future_is_not_a_backlog() {
        assert!(!is_backlog(100 * MIN_NS, 0));
    }

    // --- duplicate bars (#87) ---

    /// #87. Warm-up seeds history up to its last 1m bar, then the consumer
    /// resumes from its committed offset and can deliver those same minutes
    /// again -- a new consumer group replays everything retained. A repeated
    /// minute rolled a second copy of the bucket into the indicators.
    #[test]
    fn the_bar_gate_admits_each_minute_once_and_in_order() {
        let mut gate = BarGate::default();
        gate.seed_through(10 * MIN_NS);
        assert!(!gate.admit(9 * MIN_NS), "already seeded");
        assert!(!gate.admit(10 * MIN_NS), "the last seeded minute itself");
        assert!(gate.admit(11 * MIN_NS));
        assert!(!gate.admit(11 * MIN_NS), "a redelivered minute");
        assert!(gate.admit(12 * MIN_NS));
    }

    #[test]
    fn an_unseeded_gate_admits_the_first_bar() {
        let mut gate = BarGate::default();
        assert!(gate.admit(0));
    }

    // --- restarts (F-40) ---

    #[test]
    fn a_minute_that_ended_before_boot_could_have_reached_the_last_runner() {
        let boot = 100 * MIN_NS;
        assert!(ended_before_boot(98 * MIN_NS, boot));
        assert!(ended_before_boot(99 * MIN_NS, boot), "ended at boot itself");
        assert!(!ended_before_boot(99 * MIN_NS + 1, boot));
        assert!(!ended_before_boot(100 * MIN_NS, boot), "still open at boot");
    }

    fn minute(n: i64, close: i64) -> Bar {
        let d = Decimal::from(close);
        Bar {
            open: d,
            high: d,
            low: d,
            close: d,
            volume: Decimal::ONE,
            ts_ns: n * MIN_NS,
        }
    }

    /// A minute's 1m bar is published the moment that minute ends.
    fn published(bar: &Bar) -> i64 {
        bar.ts_ns + MIN_NS
    }

    /// What one runner, up since before the first minute and fed each minute
    /// as it is published, decides.
    fn decided_uninterrupted(tf: Timeframe, minutes: &[Bar]) -> Vec<Bar> {
        let mut buckets = Buckets {
            roller: spec_engine::timeframe::Roller::new(tf),
            gate: BarGate::default(),
            boot_ns: i64::MIN,
            owed: false,
        };
        minutes
            .iter()
            .filter_map(|m| match buckets.minute(*m, published(m)) {
                Step::Decide(closed) => Some(closed),
                _ => None,
            })
            .collect()
    }

    /// The same minutes with the runner replaced at `boot_ns`. The old runner
    /// decides what was published before it stopped. The new one seeds from
    /// what was stored by `boot_ns` (the store `lag_ns` behind the feed), as
    /// `run_consumer_loop` does, is redelivered everything published so far,
    /// and takes the rest live.
    fn decided_across_restart(
        tf: Timeframe,
        minutes: &[Bar],
        boot_ns: i64,
        lag_ns: i64,
    ) -> Vec<Bar> {
        let before: Vec<Bar> = minutes
            .iter()
            .copied()
            .filter(|m| published(m) < boot_ns)
            .collect();
        let mut decided = decided_uninterrupted(tf, &before);
        let stored: Vec<Bar> = before
            .iter()
            .copied()
            .filter(|m| published(m) + lag_ns <= boot_ns)
            .collect();
        let split = crate::warmup::split_seed(&stored, tf, boot_ns);
        let mut roller = spec_engine::timeframe::Roller::new(tf);
        crate::warmup::hand_over(&split, &mut roller);
        let mut gate = BarGate::default();
        if let Some(through) = split.through_ns {
            gate.seed_through(through);
        }
        let mut new = Buckets {
            roller,
            gate,
            boot_ns,
            owed: split.newest_ended,
        };
        for m in minutes {
            if let Step::Decide(closed) = new.minute(*m, published(m).max(boot_ns)) {
                decided.push(closed);
            }
        }
        decided
    }

    /// F-40, as seen 2026-10-19: a daily runner restarted on Sunday never
    /// decided Friday's bar. Friday's bucket had ended, so warm-up fed it to
    /// the indicators, and Monday's first minute found no bucket to close.
    #[test]
    fn a_daily_bucket_that_ended_before_the_restart_is_decided_at_the_next_session() {
        const DAY: i64 = 24 * 60;
        // Friday 13:30-19:59 UTC, then Monday's first minute.
        let minutes = [minute(810, 1), minute(1199, 2), minute(3 * DAY + 810, 3)];
        let sunday = 2 * DAY * MIN_NS + 22 * 60 * MIN_NS;
        let decided = decided_across_restart(Timeframe::D1, &minutes, sunday, 0);
        assert_eq!(
            decided.len(),
            1,
            "Friday's bar, decided at Monday's first minute"
        );
        assert_eq!(decided[0].ts_ns, minutes[0].ts_ns);
        assert_eq!(decided[0].close, Decimal::from(2));
        assert_eq!(decided, decided_uninterrupted(Timeframe::D1, &minutes));
    }

    /// The other side of F-40's rule. The store can lag the feed: here the
    /// minute that closed [0, 5) reached the old runner, which decided the
    /// bucket, but was not stored when the new runner booted. The new runner
    /// holds [0, 5) as undecided, and the redelivered minute closes it. That
    /// minute ended before boot, so the bucket is warmed, not decided twice.
    #[test]
    fn an_owed_bucket_closed_by_a_minute_from_before_boot_is_not_decided_again() {
        let minutes: Vec<Bar> = (0..=10).map(|n| minute(n, n + 1)).collect();
        let boot = 6 * MIN_NS + 30 * 1_000_000_000;
        let decided = decided_across_restart(Timeframe::M5, &minutes, boot, MIN_NS);
        assert_eq!(decided, decided_uninterrupted(Timeframe::M5, &minutes));
        let starts: Vec<i64> = decided.iter().map(|b| b.ts_ns / MIN_NS).collect();
        assert_eq!(starts, vec![0, 5], "each bucket once");
    }

    proptest::proptest! {
        /// Principle 8 across a restart (F-40): replacing the runner at any
        /// moment, mid-session or in a gap between sessions, decides exactly
        /// what one uninterrupted runner decides. Each bucket is decided once,
        /// by one runner, from the same bars.
        #[test]
        fn a_restart_decides_what_an_uninterrupted_runner_decides(
            gaps in proptest::collection::vec(
                proptest::prop_oneof![8 => 1i64..4, 1 => 300i64..3_000], 1..300),
            tf in proptest::sample::select(vec![
                Timeframe::M5, Timeframe::M15, Timeframe::H1, Timeframe::D1,
            ]),
            restart_after in 0usize..300,
            delay_minutes in 0i64..3_000,
        ) {
            let mut n = 0;
            let minutes: Vec<Bar> = gaps
                .iter()
                .map(|gap| {
                    n += gap;
                    minute(n, n % 97 + 1)
                })
                .collect();
            let after = &minutes[restart_after.min(minutes.len() - 1)];
            // Half a minute off the grid, so no minute is published at boot.
            let boot = published(after) + delay_minutes * MIN_NS + 30 * 1_000_000_000;
            proptest::prop_assert_eq!(
                decided_across_restart(tf, &minutes, boot, 0),
                decided_uninterrupted(tf, &minutes)
            );
        }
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
        // #86 kill-switch state as core-api would return it.
        stored_peak: Option<Decimal>,
        stored_halted: bool,
        risk_read_fails: bool,
        peaks: Arc<Mutex<Vec<Decimal>>>,
        halts: Arc<Mutex<Vec<String>>>,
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

        async fn risk_state(
            &self,
            _id: &str,
            _version: i32,
        ) -> Result<crate::registry_client::RiskState, CoreApiError> {
            if self.risk_read_fails {
                return Err(CoreApiError::Status(502, "down".into()));
            }
            Ok(crate::registry_client::RiskState {
                peak_equity: self.stored_peak,
                halted: self.stored_halted,
            })
        }

        async fn record_peak(
            &self,
            _id: &str,
            _version: i32,
            peak: Decimal,
        ) -> Result<(), CoreApiError> {
            self.peaks.lock().unwrap().push(peak);
            Ok(())
        }

        async fn record_halt(
            &self,
            _id: &str,
            _version: i32,
            _ts_ns: i64,
            reason: &str,
        ) -> Result<(), CoreApiError> {
            self.halts.lock().unwrap().push(reason.to_string());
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
        async fn get_working_orders(
            &self,
            _strategy_id: &str,
        ) -> Result<Vec<crate::core_api_client::OwnWorkingOrder>, CoreApiError> {
            Ok(Vec::new())
        }
        async fn cancel_working_order(
            &self,
            _strategy_id: &str,
            _client_order_id: &str,
        ) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn submit_order(&self, _: &serde_json::Value) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn close_position(&self, _: &str, _cancel_resting: bool) -> Result<(), CoreApiError> {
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
                atr: None,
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
            // A fixed regular-session instant, so the shape this asserts
            // does not depend on when the suite runs.
            1_786_973_460_000_000_000,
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

    // --- #86: the kill switch survives a restart ---

    /// Equity with no intraday loss (`last_equity == equity`), so only the
    /// drawdown-from-peak kill can fire.
    struct FlatDayClient(Decimal);

    impl CoreApiClient for FlatDayClient {
        async fn get_working_orders(
            &self,
            _strategy_id: &str,
        ) -> Result<Vec<crate::core_api_client::OwnWorkingOrder>, CoreApiError> {
            Ok(Vec::new())
        }
        async fn cancel_working_order(
            &self,
            _strategy_id: &str,
            _client_order_id: &str,
        ) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn submit_order(&self, _: &serde_json::Value) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn close_position(&self, _: &str, _cancel_resting: bool) -> Result<(), CoreApiError> {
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
                equity: self.0,
                last_equity: self.0,
            })
        }
    }

    async fn one_bar<C: CoreApiClient>(
        client: &C,
        reporter: &RecordingReporter,
        halted: &mut bool,
    ) -> RecordingSink {
        let spec = kill_switch_spec(); // max_drawdown_kill_pct 50
        let all_symbols = vec!["AAPL.US".to_string()];
        let mut engine = StrategyEngine::from_any(&AnySpec::V1(spec)).unwrap();
        let mut sink = RecordingSink::default();
        let mut peak = PeakTracker::new();
        let mut report = FirstBarReport::new("halt-test".into(), 3);
        on_closed_bar(
            &mut engine,
            client,
            &mut sink,
            &mut peak,
            "AAPL.US",
            &all_symbols,
            &bar(100),
            Some(Decimal::from(5)),
            None,
            Protection::Attached,
            1_786_973_460_000_000_000,
            halted,
            Some((&mut report, reporter)),
        )
        .await;
        sink
    }

    /// #86. A 55% drawdown from a 200k peak must still halt after a restart.
    /// A fresh process used to seed its peak at the CURRENT 90k and see no
    /// drawdown at all.
    #[tokio::test]
    async fn a_restored_peak_still_fires_the_drawdown_kill_after_a_restart() {
        let reporter = RecordingReporter {
            stored_peak: Some(Decimal::from(200_000)),
            ..Default::default()
        };
        let mut halted = false;
        let sink = one_bar(
            &FlatDayClient(Decimal::from(90_000)),
            &reporter,
            &mut halted,
        )
        .await;
        assert!(halted, "{:?}", sink.actions);
        assert!(matches!(
            sink.actions.last(),
            Some(OrderAction::Halt {
                reason: spec_engine::HaltReason::MaxDrawdownKill
            })
        ));
    }

    /// A version that was halted stays halted across a restart, even if equity
    /// has since recovered above the kill threshold -- as in the backtest,
    /// where a halt ends the run.
    #[tokio::test]
    async fn a_stored_halt_keeps_the_strategy_halted_after_a_restart() {
        let reporter = RecordingReporter {
            stored_peak: Some(Decimal::from(100_000)),
            stored_halted: true,
            ..Default::default()
        };
        let mut halted = false;
        let sink = one_bar(
            &FlatDayClient(Decimal::from(100_000)),
            &reporter,
            &mut halted,
        )
        .await;
        assert!(halted);
        assert!(sink.actions.is_empty(), "{:?}", sink.actions);
    }

    /// The peak and the halt are reported so the NEXT process can resume them.
    #[tokio::test]
    async fn a_new_peak_and_a_halt_are_persisted() {
        let reporter = RecordingReporter::default();
        let mut halted = false;
        // KillSwitchClient: equity 40k against last_equity 100k -> daily-loss halt.
        one_bar(&KillSwitchClient, &reporter, &mut halted).await;
        assert!(halted);
        assert_eq!(*reporter.peaks.lock().unwrap(), vec![Decimal::from(40_000)]);
        assert_eq!(reporter.halts.lock().unwrap().len(), 1);
    }

    /// Unreadable state must not be mistaken for "fresh": trading on a peak
    /// re-seeded at current equity is the defect. The bar is skipped, exactly
    /// as an unreadable position read skips it.
    #[tokio::test]
    async fn an_unreadable_risk_state_skips_the_bar() {
        let reporter = RecordingReporter {
            risk_read_fails: true,
            ..Default::default()
        };
        let mut halted = false;
        let sink = one_bar(&KillSwitchClient, &reporter, &mut halted).await;
        assert!(!halted);
        assert!(sink.actions.is_empty(), "{:?}", sink.actions);
    }

    // --- #154: an entry resting at the broker is not entered again ---

    /// A broker scripted by the test: the orders it lists as ours, the
    /// positions it reports, and whether the working-orders read fails. Logs
    /// every read and every cancel.
    #[derive(Default)]
    struct RestingBroker {
        working: Mutex<Vec<OwnWorkingOrder>>,
        positions: Mutex<Vec<spec_engine::Position>>,
        working_read_fails: Mutex<bool>,
        reads: Mutex<Vec<&'static str>>,
        asked_for: Mutex<Vec<String>>,
        /// The day the next driven bar starts on: one daily bar per call.
        next_day: Mutex<i64>,
    }

    impl CoreApiClient for RestingBroker {
        async fn get_working_orders(
            &self,
            strategy_id: &str,
        ) -> Result<Vec<OwnWorkingOrder>, CoreApiError> {
            self.reads.lock().unwrap().push("working_orders");
            self.asked_for.lock().unwrap().push(strategy_id.to_string());
            if *self.working_read_fails.lock().unwrap() {
                return Err(CoreApiError::Status(502, "down".into()));
            }
            Ok(self.working.lock().unwrap().clone())
        }
        async fn cancel_working_order(
            &self,
            _strategy_id: &str,
            _client_order_id: &str,
        ) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn submit_order(&self, _: &serde_json::Value) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn close_position(&self, _: &str, _cancel_resting: bool) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn cancel_orders(&self, _instrument_id: &str) -> Result<(), CoreApiError> {
            Ok(())
        }
        async fn get_positions(&self) -> Result<Vec<spec_engine::Position>, CoreApiError> {
            self.reads.lock().unwrap().push("positions");
            Ok(self.positions.lock().unwrap().clone())
        }
        async fn get_equity(&self) -> Result<crate::core_api_client::EquitySnapshot, CoreApiError> {
            Ok(crate::core_api_client::EquitySnapshot {
                equity: Decimal::from(100_000),
                last_equity: Decimal::from(100_000),
            })
        }
    }

    const DAY: i64 = 86_400_000_000_000;

    /// Submitted at the close of the third bar (day 2), where the RSI entry
    /// is decided on these fixtures' daily bars.
    fn own(symbol: &str, side: spec_engine::OrderSide, id: &str) -> OwnWorkingOrder {
        OwnWorkingOrder {
            order: spec_engine::WorkingOrder {
                symbol: symbol.into(),
                side,
                submitted_ns: 3 * DAY,
            },
            client_order_id: id.into(),
        }
    }

    /// RsiThreshold(2, below 30) on one symbol: level-triggered, so a falling
    /// series keeps the entry flag true bar after bar.
    fn rsi_engine() -> StrategyEngine {
        let mut spec = kill_switch_spec();
        spec.universe = Universe::Static(UniverseStatic {
            asset_class: SpecAssetClass::UsEquity,
            symbols: vec!["AAPL.US".to_string()],
        });
        spec.signals = vec![SpecSignal::RsiThreshold {
            id: "rsi".to_string(),
            period: 2,
            enter_below: 30.0,
            exit_above: None,
        }];
        StrategyEngine::from_any(&AnySpec::V1(spec)).unwrap()
    }

    async fn drive_bar(
        engine: &mut StrategyEngine,
        broker: &RestingBroker,
        sink: &mut RecordingSink,
        close: i64,
    ) {
        let mut peak = PeakTracker::new();
        let mut halted = false;
        let day = {
            let mut next = broker.next_day.lock().unwrap();
            *next += 1;
            *next - 1
        };
        let mut daily = bar(close);
        daily.ts_ns = day * DAY;
        on_closed_bar(
            engine,
            broker,
            sink,
            &mut peak,
            "AAPL.US",
            &["AAPL.US".to_string()],
            &daily,
            Some(Decimal::from(5)),
            None,
            Protection::Attached,
            1_786_973_460_000_000_000,
            &mut halted,
            None::<(&mut FirstBarReport, &RecordingReporter)>,
        )
        .await;
    }

    fn entries(sink: &RecordingSink) -> usize {
        sink.actions
            .iter()
            .filter(|a| matches!(a, OrderAction::Enter { .. }))
            .count()
    }

    fn attributed_sink() -> RecordingSink {
        RecordingSink {
            strategy_id: "rsi-154".into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn an_entry_resting_at_the_broker_is_not_entered_again_154() {
        let mut engine = rsi_engine();
        let broker = RestingBroker::default();
        let mut sink = attributed_sink();
        for close in [20, 19, 18] {
            drive_bar(&mut engine, &broker, &mut sink, close).await;
        }
        assert_eq!(entries(&sink), 1, "RSI(2) reaches 0 on the third bar");

        // The entry rests: the broker lists it, no position appears.
        *broker.working.lock().unwrap() =
            vec![own("AAPL.US", spec_engine::OrderSide::Buy, "capy-entry")];
        for close in [17, 16, 15] {
            drive_bar(&mut engine, &broker, &mut sink, close).await;
        }
        assert_eq!(entries(&sink), 1, "entered again while the entry rested");
        assert_eq!(
            broker.asked_for.lock().unwrap().last().map(String::as_str),
            Some("rsi-154"),
            "asked for the orders under the id the sink tags them with"
        );

        // Cancelled or expired: gone from the broker, nothing filled. One bar
        // of grace (it might have filled with positions lagging), then the
        // strategy can enter again rather than being stuck.
        broker.working.lock().unwrap().clear();
        drive_bar(&mut engine, &broker, &mut sink, 14).await;
        assert_eq!(entries(&sink), 1, "the grace bar enters nothing");
        drive_bar(&mut engine, &broker, &mut sink, 13).await;
        assert_eq!(entries(&sink), 2);
    }

    /// A GTC entry that never fills is abandoned after the bound, and the
    /// cancel names exactly our entry-side orders on that symbol -- never a
    /// symbol-wide cancel.
    #[tokio::test]
    async fn a_stale_entry_is_cancelled_by_its_own_ids_only() {
        let mut engine = rsi_engine();
        let broker = RestingBroker::default();
        let mut sink = attributed_sink();
        for close in [20, 19, 18] {
            drive_bar(&mut engine, &broker, &mut sink, close).await;
        }
        *broker.working.lock().unwrap() = vec![
            own("AAPL.US", spec_engine::OrderSide::Buy, "capy-entry"),
            // A reducing-side order and another symbol's entry: not this cancel's.
            own("AAPL.US", spec_engine::OrderSide::Sell, "capy-stop"),
            own("MSFT.US", spec_engine::OrderSide::Buy, "capy-msft"),
        ];
        let mut close = 17;
        for _ in 0..spec_engine::MAX_ENTRY_REST_BARS {
            drive_bar(&mut engine, &broker, &mut sink, close).await;
            close -= 1;
        }
        let cancels: Vec<&OrderAction> = sink
            .actions
            .iter()
            .filter(|a| matches!(a, OrderAction::CancelEntry { .. }))
            .collect();
        assert_eq!(
            cancels,
            vec![&OrderAction::CancelEntry {
                symbol: "AAPL.US".into(),
                client_order_ids: vec!["capy-entry".into()],
            }]
        );
        assert_eq!(entries(&sink), 1);
    }

    /// Orders before the position, as the protection sweep reads (#79): an
    /// entry filling between the reads then shows as a position, never as
    /// "flat with nothing working".
    #[tokio::test]
    async fn working_orders_are_read_before_positions() {
        let mut engine = rsi_engine();
        let broker = RestingBroker::default();
        let mut sink = attributed_sink();
        drive_bar(&mut engine, &broker, &mut sink, 20).await;
        assert_eq!(
            *broker.reads.lock().unwrap(),
            vec!["working_orders", "positions"]
        );
    }

    /// #154 review: a failed working-orders read must not delay the exit of a
    /// held position -- positions are still read and exits still decided.
    #[tokio::test]
    async fn an_unreadable_working_order_read_still_exits_a_held_position() {
        let mut engine = rsi_engine();
        let broker = RestingBroker {
            working_read_fails: Mutex::new(true),
            positions: Mutex::new(positions_of("AAPL.US", "10")), // avg 100
            ..Default::default()
        };
        let mut sink = attributed_sink();
        drive_bar(&mut engine, &broker, &mut sink, 100).await; // first sighting
        drive_bar(&mut engine, &broker, &mut sink, 94).await; // below the 95 stop
        assert!(
            sink.actions
                .iter()
                .any(|a| matches!(a, OrderAction::Exit { symbol, .. } if symbol == "AAPL.US")),
            "{:?}",
            sink.actions
        );
        assert!(broker.reads.lock().unwrap().contains(&"positions"));
    }

    /// ...and a flat symbol enters nothing on the guess, until a read succeeds.
    #[tokio::test]
    async fn an_unreadable_working_order_read_enters_nothing() {
        let mut engine = rsi_engine();
        let broker = RestingBroker {
            working_read_fails: Mutex::new(true),
            ..Default::default()
        };
        let mut sink = attributed_sink();
        for close in [20, 19, 18, 17] {
            drive_bar(&mut engine, &broker, &mut sink, close).await;
        }
        assert_eq!(entries(&sink), 0, "{:?}", sink.actions);
        *broker.working_read_fails.lock().unwrap() = false;
        drive_bar(&mut engine, &broker, &mut sink, 16).await;
        assert_eq!(entries(&sink), 1);
    }

    /// #154 second review: a process that restarts while its entry rests still
    /// abandons it on the entry's 5th bar. The fresh engine has no memory of the
    /// entry; the broker's submission time is all it needs.
    #[tokio::test]
    async fn a_restarted_bot_still_abandons_a_stale_entry_on_time() {
        let broker = RestingBroker::default();
        *broker.working.lock().unwrap() =
            vec![own("AAPL.US", spec_engine::OrderSide::Buy, "capy-entry")];
        // Submitted at the close of day 2; the restarted process's first bar
        // is day 5, the entry's 3rd resting bar.
        *broker.next_day.lock().unwrap() = 5;
        let mut restarted = rsi_engine();
        let mut sink = attributed_sink();
        for close in [15, 14] {
            drive_bar(&mut restarted, &broker, &mut sink, close).await;
        }
        assert!(sink.actions.is_empty(), "{:?}", sink.actions);
        drive_bar(&mut restarted, &broker, &mut sink, 13).await; // day 7
        assert_eq!(
            sink.actions,
            vec![OrderAction::CancelEntry {
                symbol: "AAPL.US".into(),
                client_order_ids: vec!["capy-entry".into()],
            }]
        );
    }

    /// One RSI entry decided on day 2 of 20, 19, 18, with `max_positions: 1`.
    fn capped_rsi_engine() -> StrategyEngine {
        let mut spec = kill_switch_spec();
        spec.universe = Universe::Static(UniverseStatic {
            asset_class: SpecAssetClass::UsEquity,
            symbols: vec!["AAPL.US".to_string()],
        });
        spec.signals = vec![SpecSignal::RsiThreshold {
            id: "rsi".to_string(),
            period: 2,
            enter_below: 30.0,
            exit_above: None,
        }];
        spec.risk.max_positions = 1;
        StrategyEngine::from_any(&AnySpec::V1(spec)).unwrap()
    }

    /// F-51. A share of something else in the account, bought by hand or by
    /// another bot, is not this strategy's position: with `max_positions: 1`
    /// it used to refuse every entry. Its size does not count either (it was
    /// also added to `max_gross_exposure`).
    #[tokio::test]
    async fn a_position_the_spec_does_not_trade_leaves_its_limits_alone() {
        let mut engine = capped_rsi_engine();
        let mut others = positions_of("BRZE.US", "1");
        others.extend(positions_of("MDB.US", "-3000")); // 3x the equity, short
        let broker = RestingBroker {
            positions: Mutex::new(others),
            ..Default::default()
        };
        let mut sink = attributed_sink();
        for close in [20, 19, 18] {
            drive_bar(&mut engine, &broker, &mut sink, close).await;
        }
        assert_eq!(entries(&sink), 1, "{:?}", sink.actions);
        assert_eq!(engine.entry_block("AAPL.US"), None);
    }

    /// The other half of F-51: a position in a symbol the spec DOES trade is
    /// still its one position, whoever opened it.
    #[tokio::test]
    async fn a_position_in_the_specs_own_symbol_still_stops_an_entry() {
        let mut engine = capped_rsi_engine();
        let broker = RestingBroker {
            positions: Mutex::new(positions_of("AAPL.US", "1")),
            ..Default::default()
        };
        let mut sink = attributed_sink();
        for close in [100, 99, 98] {
            drive_bar(&mut engine, &broker, &mut sink, close).await;
        }
        assert_eq!(entries(&sink), 0, "{:?}", sink.actions);
    }

    /// A blocked entry signal names what blocked it; "no order" alone hid
    /// F-51 for two months.
    #[tokio::test]
    async fn a_blocked_entry_says_what_blocked_it() {
        let mut engine = capped_rsi_engine();
        let broker = RestingBroker {
            working_read_fails: Mutex::new(true),
            ..Default::default()
        };
        let mut sink = attributed_sink();
        for close in [20, 19, 18] {
            drive_bar(&mut engine, &broker, &mut sink, close).await;
        }
        let block = engine.entry_block("AAPL.US");
        assert_eq!(block, Some(EntryBlock::WorkingOrdersUnknown));
        assert_eq!(
            decision_log("AAPL.US", &[], &[], block, &[]).decision,
            "no order: entry blocked, working orders could not be read"
        );
        assert_eq!(
            decision_log(
                "AAPL.US",
                &[],
                &[],
                Some(EntryBlock::Limit(EntryLimit::MaxPositions)),
                &[]
            )
            .decision,
            "no order: entry blocked, max_positions reached"
        );
    }

    /// An unattributed boot tags no orders, so it has none it could find; it
    /// does not spend a broker read looking.
    #[tokio::test]
    async fn an_unattributed_sink_reads_no_working_orders() {
        let mut engine = rsi_engine();
        let broker = RestingBroker::default();
        let mut sink = RecordingSink::default();
        drive_bar(&mut engine, &broker, &mut sink, 20).await;
        assert_eq!(*broker.reads.lock().unwrap(), vec!["positions"]);
    }

    /// The line a no-trade bar logs: the position it saw, the RSI against its
    /// thresholds, and that nothing was ordered (2026-10-16: a day of no
    /// orders from an RSI(2) strategy, and nothing in its log to say why).
    #[test]
    fn a_bar_that_trades_nothing_still_says_why() {
        let readings = [SignalReading {
            id: "rsi2_washout".to_string(),
            entry: false,
            exit: false,
            reading: spec_engine::Reading::Rsi {
                period: 2,
                value: "41.2573".parse().unwrap(),
                enter_below: Decimal::from(10),
                exit_above: Some(Decimal::from(60)),
            },
        }];
        assert_eq!(
            decision_log("SOXL.US", &[], &readings, None, &[]),
            DecisionLog {
                position: "flat".to_string(),
                signals: "rsi2_washout: RSI(2) 41.26 (enter below 10, exit above 60) -> no signal"
                    .to_string(),
                decision: "no order".to_string(),
            }
        );
    }

    #[test]
    fn a_bar_that_trades_names_the_order_and_the_position_it_saw() {
        let held = [Position {
            symbol: "SOXL.US".to_string(),
            qty: "12.000".parse().unwrap(),
            avg_price: Decimal::from(40),
        }];
        let readings = [SignalReading {
            id: "rsi2_washout".to_string(),
            entry: false,
            exit: true,
            reading: spec_engine::Reading::NotReady,
        }];
        let exit = [Intent::Exit {
            symbol: "SOXL.US".to_string(),
            reason: spec_engine::ExitReason::Signal,
        }];
        let log = decision_log("SOXL.US", &held, &readings, None, &exit);
        assert_eq!(log.position, "12");
        assert_eq!(log.signals, "rsi2_washout: warming up -> exit");
        assert_eq!(log.decision, "exit (Signal)");

        let enter = [Intent::Enter {
            symbol: "SOXL.US".to_string(),
            side: spec_engine::Side::Long,
            target_fraction: "0.05".parse().unwrap(),
            exit_override: Default::default(),
        }];
        assert_eq!(
            decision_log("SOXL.US", &[], &[], None, &enter).decision,
            "enter long at 5% of equity"
        );
        // Another symbol's position is not this one's; a DCA spec has no
        // signals to read.
        let other = decision_log("AAPL.US", &held, &[], None, &[]);
        assert_eq!(
            (other.position.as_str(), other.signals.as_str()),
            ("flat", "none")
        );
    }
}
