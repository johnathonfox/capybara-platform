//! `Interpreter::new()` is the cross-field validation gate; `on_bar()` is
//! the per-symbol, per-bar orchestration of indicators -> signals -> entry/
//! exit/risk -> `Intent`s. See the design doc's "Interpretation logic"
//! section for the exact per-bar flow this implements.

use std::collections::{HashMap, VecDeque};

use contracts::spec::StrategySpec;
use rust_decimal::Decimal;

use crate::exit::{
    atr_window, evaluate_exit, resolve_overrides, AtrParams, ExitParams, PositionTrack,
};
use crate::indicators::RealizedVol;
use crate::risk::{
    check_kill_switches, entry_limit, existing_gross_exposure, EntryLimit, RiskParams,
};
use crate::signals::{combine, Reading, Signal, SignalConfig, SignalState};
use crate::sizing::{target_fraction, SizingParams};
use crate::{Bar, EngineError, EvalCtx, ExitOverride, Intent, OrderSide, Side};

/// `Sizing::VolTarget` in `contracts::spec` carries no lookback field (plan
/// assumption #2) — this is spec-engine's own fixed choice for
/// `RealizedVol`'s window.
const REALIZED_VOL_LOOKBACK_BARS: usize = 20;

/// How many bars an own entry may rest unfilled before the interpreter abandons
/// it with `Intent::CancelEntry` (#154). Crypto entries are GTC, so without a
/// bound a stale entry would hold its symbol forever: while an entry works the
/// interpreter neither enters nor exits there.
///
/// A fixed interpreter choice, like `REALIZED_VOL_LOOKBACK_BARS`, and
/// deliberately not an env knob: bot-runtime, the backtester and the promotion
/// gate must all decide the same, which a per-process setting could not
/// guarantee, and the spec schema is published (a field belongs in a new spec
/// version). Counted in the spec's own timeframe bars -- see [`bars_rested`].
pub const MAX_ENTRY_REST_BARS: i64 = 5;

/// How many of the spec's bars have CLOSED since an order was submitted, as
/// seen at `bar` (#154 review).
///
/// Derived from broker-observable facts only -- the order's `submitted_ns` and
/// the bar's own timestamp -- never from a counter in memory, so a bot-runtime
/// restart (rollout, version flip, eviction) cannot reset the bound and let a
/// stale entry rest forever. `bar.ts_ns` is the bucket's START, so the bar
/// closes at `ts_ns + width`; an order decided on bar D is submitted at D's
/// close, and bar D+k then reads k.
///
/// Rounded to the nearest bar, not floored: live, a submission lands a few
/// seconds after the close that decided it (and a 1m bar reaches the runtime a
/// few seconds after its minute), which flooring would turn into one bar fewer
/// than the backtest -- whose submissions are exactly on the close
/// ([`crate::StrategyEngine::submission_ns`]). Anything under half a bar is
/// the same bar. Counts elapsed bar WIDTHS, so a gap in the bar stream (a
/// weekend on `1d`) counts toward the bound in both paths alike.
pub fn bars_rested(bar_ts_ns: i64, width_ns: i64, submitted_ns: i64) -> i64 {
    if width_ns <= 0 {
        return 0;
    }
    let closed_at = bar_ts_ns.saturating_add(width_ns);
    closed_at
        .saturating_sub(submitted_ns)
        .saturating_add(width_ns / 2)
        .div_euclid(width_ns)
        .max(0)
}

struct SymbolState {
    signals: Vec<Box<dyn Signal>>,
    /// Each signal's flags from the last `on_bar`, for [`Interpreter::readings`]
    /// only; empty until the first.
    last_states: Vec<SignalState>,
    realized_vol: Option<RealizedVol>,
    position_track: Option<PositionTrack>,
    /// An entry of ours was decided or seen working and has not yet shown up
    /// as a position. Grants exactly one bar of grace after it vanishes from
    /// the working orders (#154): a fill the positions read has not caught up
    /// with looks exactly like "flat, nothing working".
    entry_pending: bool,
    /// Why the last `on_bar`'s entry signal did not enter, for
    /// [`Interpreter::entry_block`] only.
    entry_block: Option<EntryBlock>,
    /// The last [`atr_window`] bars, kept only for a spec with `exit.atr`.
    atr_bars: Option<VecDeque<::indicators::Ohlc>>,
}

impl SymbolState {
    fn new(
        signal_configs: &[SignalConfig],
        uses_vol_target: bool,
        atr: Option<&AtrParams>,
    ) -> Self {
        Self {
            signals: signal_configs.iter().map(SignalConfig::build).collect(),
            last_states: Vec::new(),
            realized_vol: if uses_vol_target {
                Some(RealizedVol::new(REALIZED_VOL_LOOKBACK_BARS))
            } else {
                None
            },
            position_track: None,
            entry_pending: false,
            entry_block: None,
            atr_bars: atr.map(|a| VecDeque::with_capacity(atr_window(a.period))),
        }
    }

    /// Advance the ATR window with a closed bar (no-op without `exit.atr`).
    fn push_atr_bar(&mut self, bar: &Bar, period: usize) {
        if let Some(window) = self.atr_bars.as_mut() {
            if window.len() == atr_window(period) {
                window.pop_front();
            }
            window.push_back(::indicators::Ohlc {
                high: bar.high,
                low: bar.low,
                close: bar.close,
            });
        }
    }

    /// The ATR over the window, once it is full; `None` before then, so the
    /// value depends only on the last `atr_window` bars (see [`atr_window`]).
    fn atr(&self, period: usize) -> Option<Decimal> {
        let window = self.atr_bars.as_ref()?;
        if window.len() < atr_window(period) {
            return None;
        }
        let bars: Vec<::indicators::Ohlc> = window.iter().copied().collect();
        ::indicators::atr(&bars, period)
    }
}

/// What this bar may do for a symbol with no position, given our own orders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flat {
    /// Nothing of ours is working and nothing is pending: reconcile and decide
    /// as ever.
    Free,
    /// Our entry is still working at the broker, and has rested this many bars
    /// (the oldest one, if several).
    EntryWorking(i64),
    /// Our entry just left the working orders with no position showing: one
    /// bar of grace before trusting that it did not fill.
    Grace,
    /// The working orders could not be read: never enter on a guess.
    Unknown,
}

/// One signal's part in the last decision on a symbol, for the runner's
/// decision log (bot-runtime `driver::decision_log`). Read-only: nothing in a
/// decision reads it back.
#[derive(Debug, Clone, PartialEq)]
pub struct SignalReading {
    /// The spec's id for the signal (`rsi2_washout`).
    pub id: String,
    pub entry: bool,
    pub exit: bool,
    pub reading: Reading,
}

/// Why an entry signal on a symbol without a position asked for no order, for
/// the runner's decision log. Nothing in a decision reads it back (F-51: a
/// blocked entry logged the same "no order" as no signal at all, for two
/// months).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryBlock {
    /// Our entry is still working at the broker.
    EntryWorking,
    /// Our entry just left the working orders; one bar of grace.
    Grace,
    /// The working orders could not be read.
    WorkingOrdersUnknown,
    /// The spec's ATR is not computable yet.
    AtrNotReady,
    /// The sizing rule gave no size yet (realized volatility not warm).
    NoSize,
    /// The spec's `max_positions` or `max_gross_exposure`.
    Limit(EntryLimit),
}

/// THE strategy-spec interpreter. See the crate's top-level docs.
pub struct Interpreter {
    signal_configs: Vec<SignalConfig>,
    /// The spec's signal ids, in `signal_configs` order.
    signal_ids: Vec<String>,
    entry_rule: contracts::spec::EntryRule,
    sizing: SizingParams,
    exit_params: ExitParams,
    risk_params: RiskParams,
    uses_vol_target: bool,
    side: Side,
    /// The spec timeframe's bar width, for [`bars_rested`].
    bar_width_ns: i64,
    symbols: HashMap<String, SymbolState>,
}

impl Interpreter {
    /// Cross-field validation happens here (sma fast < slow, exit-threshold
    /// consistency, at least one signal, `max_positions > 0`) — the
    /// semantics `contracts::spec` deliberately left out. `f64` spec params
    /// are converted to `Decimal` exactly once, here. Never panics.
    ///
    /// `side` is passed explicitly rather than read off `spec`: the v0.1
    /// `StrategySpec` shape this takes has no `side` field at all (only the
    /// v0.2 `SignalBasedBody` does) — callers resolve a spec's side (or
    /// default to `Side::Long` for v0.1) before calling this.
    ///
    /// Exit-threshold bounds are **direction-aware**, per the short-geometry
    /// table (`docs/superpowers/specs/2026-07-23-short-trading-design.md`):
    /// a long's stop is subtracted from entry and its target added, so
    /// `stop_loss_pct`/`trailing_stop_pct` need the `(0, 100)` bound (else
    /// the level goes to zero or negative) while `take_profit_pct` only
    /// needs to be positive. A short inverts this — stop is added, target
    /// subtracted — so the `(0, 100)` bound moves to `take_profit_pct`
    /// while `stop_loss_pct`/`trailing_stop_pct` only need to be positive.
    pub fn new(spec: &StrategySpec, side: Side) -> Result<Self, EngineError> {
        if spec.signals.is_empty() {
            return Err(EngineError::InvalidSpec(
                "spec must declare at least one signal".into(),
            ));
        }
        let signal_configs: Vec<SignalConfig> = spec
            .signals
            .iter()
            .map(SignalConfig::from_spec)
            .collect::<Result<_, _>>()?;
        let signal_ids = spec.signals.iter().map(signal_id).collect();

        let exit_params = ExitParams {
            stop_loss_pct: crate::f64_to_decimal("exit.stop_loss_pct", spec.exit.stop_loss_pct)?,
            take_profit_pct: spec
                .exit
                .take_profit_pct
                .map(|v| crate::f64_to_decimal("exit.take_profit_pct", v))
                .transpose()?,
            trailing_stop_pct: spec
                .exit
                .trailing_stop_pct
                .map(|v| crate::f64_to_decimal("exit.trailing_stop_pct", v))
                .transpose()?,
            time_stop_bars: spec.exit.time_stop_bars,
            atr: spec.exit.atr.as_ref().map(atr_params).transpose()?,
        };
        let hundred = Decimal::from(100);
        match side {
            Side::Long => {
                // Long: stop/trailing are subtracted from entry/trailing-high,
                // so they must stay in (0, 100) to keep the level positive;
                // take_profit is added, so it only needs to be positive.
                if exit_params.stop_loss_pct <= Decimal::ZERO
                    || exit_params.stop_loss_pct >= hundred
                {
                    return Err(EngineError::InvalidSpec(format!(
                        "exit.stop_loss_pct must be in (0, 100), got {}",
                        spec.exit.stop_loss_pct
                    )));
                }
                if let Some(tp) = exit_params.take_profit_pct {
                    if tp <= Decimal::ZERO {
                        return Err(EngineError::InvalidSpec(
                            "exit.take_profit_pct must be positive".into(),
                        ));
                    }
                }
                if let Some(tr) = exit_params.trailing_stop_pct {
                    if tr <= Decimal::ZERO || tr >= hundred {
                        return Err(EngineError::InvalidSpec(
                            "exit.trailing_stop_pct must be in (0, 100)".into(),
                        ));
                    }
                }
            }
            Side::Short => {
                // Short: geometry inverts (short-geometry table) — stop/trailing
                // are ADDED (stop above entry, trailing off a running low), so
                // they only need to be positive; take_profit is SUBTRACTED
                // (target below entry), so it must stay in (0, 100) to keep the
                // level positive.
                if exit_params.stop_loss_pct <= Decimal::ZERO {
                    return Err(EngineError::InvalidSpec(format!(
                        "exit.stop_loss_pct must be positive for a short, got {}",
                        spec.exit.stop_loss_pct
                    )));
                }
                if let Some(tp) = exit_params.take_profit_pct {
                    if tp <= Decimal::ZERO || tp >= hundred {
                        return Err(EngineError::InvalidSpec(
                            "exit.take_profit_pct must be in (0, 100) for a short".into(),
                        ));
                    }
                }
                if let Some(tr) = exit_params.trailing_stop_pct {
                    if tr <= Decimal::ZERO {
                        return Err(EngineError::InvalidSpec(
                            "exit.trailing_stop_pct must be positive for a short".into(),
                        ));
                    }
                }
            }
        }

        if let Some(atr) = exit_params.atr.as_ref() {
            // Each ATR leg is bounded by its percent twin, so the twin must
            // exist: that bound is what keeps every level valid for its side
            // (the checks above) and keeps `stop_loss_pct` the spec's
            // worst-case loss.
            if atr.take_profit_mult.is_some() && exit_params.take_profit_pct.is_none() {
                return Err(EngineError::InvalidSpec(
                    "exit.atr.take_profit_mult needs exit.take_profit_pct as its bound".into(),
                ));
            }
            if atr.trailing_stop_mult.is_some() && exit_params.trailing_stop_pct.is_none() {
                return Err(EngineError::InvalidSpec(
                    "exit.atr.trailing_stop_mult needs exit.trailing_stop_pct as its bound".into(),
                ));
            }
        }

        let sizing = SizingParams::from_spec(&spec.sizing)?;

        if spec.risk.max_positions == 0 {
            return Err(EngineError::InvalidSpec(
                "risk.max_positions must be > 0".into(),
            ));
        }
        let risk_params = RiskParams {
            max_positions: spec.risk.max_positions,
            max_gross_exposure: crate::f64_to_decimal(
                "risk.max_gross_exposure",
                spec.risk.max_gross_exposure,
            )?,
            daily_loss_kill_pct: crate::f64_to_decimal(
                "risk.daily_loss_kill_pct",
                spec.risk.daily_loss_kill_pct,
            )?,
            max_drawdown_kill_pct: crate::f64_to_decimal(
                "risk.max_drawdown_kill_pct",
                spec.risk.max_drawdown_kill_pct,
            )?,
        };

        let uses_vol_target = matches!(sizing, SizingParams::VolTarget { .. });

        Ok(Self {
            signal_configs,
            signal_ids,
            entry_rule: spec.entry.rule,
            sizing,
            exit_params,
            risk_params,
            uses_vol_target,
            side,
            bar_width_ns: crate::timeframe::bucket_width_ns(spec.schedule.timeframe),
            symbols: HashMap::new(),
        })
    }

    /// Advance INDICATOR state on a bar the runtime will not trade on --
    /// warm-up history and a backlog replay (#84).
    ///
    /// Deliberately NOT `on_bar` with an empty context. Position tracking and
    /// the kill switches describe the live account, which a replayed bar knows
    /// nothing about: an empty context told the reconciler every tracked
    /// position had closed, and a rising replay opened phantom tracks at
    /// replayed prices that the first live bar then trusted. Signals and
    /// realized volatility are the only state a bar can honestly advance.
    pub fn warm(&mut self, symbol: &str, bar: &Bar) {
        let uses_vol_target = self.uses_vol_target;
        let signal_configs = &self.signal_configs;
        let atr = self.exit_params.atr;
        let state = self
            .symbols
            .entry(symbol.to_string())
            .or_insert_with(|| SymbolState::new(signal_configs, uses_vol_target, atr.as_ref()));
        if let Some(rv) = state.realized_vol.as_mut() {
            rv.update(bar.close, bar.ts_ns);
        }
        if let Some(a) = atr {
            state.push_atr_bar(bar, a.period);
        }
        // Signals read only `news`/`funding` from the context; a replayed bar
        // has neither, exactly as warm-up never supplied them.
        let ctx = EvalCtx {
            positions: &[],
            working_orders: Some(&[]),
            equity: Decimal::ZERO,
            day_start_equity: Decimal::ZERO,
            peak_equity: Decimal::ZERO,
            news: None,
            funding: None,
        };
        for signal in state.signals.iter_mut() {
            signal.update(bar, &ctx);
        }
    }

    /// Each signal's flags and [`Reading`] from the last `on_bar` for
    /// `symbol`, in spec order; empty before the first (or on a Halt bar,
    /// which advances no signal). For a log line; no decision reads it.
    pub fn readings(&self, symbol: &str) -> Vec<SignalReading> {
        let Some(state) = self.symbols.get(symbol) else {
            return Vec::new();
        };
        state
            .last_states
            .iter()
            .zip(&state.signals)
            .zip(&self.signal_ids)
            .map(|((s, signal), id)| SignalReading {
                id: id.clone(),
                entry: s.entry,
                exit: s.exit,
                reading: signal.reading(),
            })
            .collect()
    }

    /// Why the last `on_bar` for `symbol` had an entry signal, no position and
    /// no entry; `None` when that is not what happened.
    pub fn entry_block(&self, symbol: &str) -> Option<EntryBlock> {
        self.symbols.get(symbol)?.entry_block
    }

    /// The bar-clock instant an order decided on `bar` is submitted: the
    /// bar's close. See [`crate::StrategyEngine::submission_ns`].
    pub fn submission_ns(&self, bar: &Bar) -> i64 {
        bar.ts_ns.saturating_add(self.bar_width_ns)
    }

    /// Feed one symbol's closed timeframe-bar. Returns the intents this
    /// close produces (possibly empty). Pure w.r.t. inputs; deterministic.
    pub fn on_bar(&mut self, symbol: &str, bar: &Bar, ctx: &EvalCtx) -> Vec<Intent> {
        let mut intents = Vec::new();

        if let Some(reason) = check_kill_switches(
            &self.risk_params,
            ctx.equity,
            ctx.day_start_equity,
            ctx.peak_equity,
        ) {
            // Contract: `Halt` means the runtime must flatten and STOP
            // feeding this strategy bars. Indicators/signals are
            // intentionally not advanced on a Halt bar — there's no future
            // bar that will need their state, and running the update loop
            // below would compute values nobody consumes.
            intents.push(Intent::Halt { reason });
            return intents;
        }

        let entry_side = self.side.entry_order_side();
        // Other symbols whose entry we decided or saw working and that have
        // not shown up as a position -- they hold a `max_positions` slot even
        // when the working-orders read lags or failed.
        let pending_elsewhere: Vec<String> = self
            .symbols
            .iter()
            .filter(|(s, st)| s.as_str() != symbol && st.entry_pending)
            .map(|(s, _)| s.clone())
            .collect();

        let uses_vol_target = self.uses_vol_target;
        let signal_configs = &self.signal_configs;
        let atr = self.exit_params.atr;
        let state = self
            .symbols
            .entry(symbol.to_string())
            .or_insert_with(|| SymbolState::new(signal_configs, uses_vol_target, atr.as_ref()));

        // Reconciliation is bidirectional: a ctx position that vanished
        // drops our tracking (closed elsewhere / broker-side stop filled);
        // a ctx position that *appeared* while we have no tracking (bot
        // restart with a live open position, or a position opened
        // externally) initializes tracking from it so the exit arm runs
        // below instead of the entry arm — otherwise we'd double-enter an
        // already-open position and never run its stop/take-profit/
        // trailing/time-stop.
        //
        // #154: "no position" is not always "closed elsewhere". While a symbol
        // holds no position, what this bar may do depends on our own orders:
        //
        // - Our entry is WORKING (an extended-session limit can rest for many
        //   bars): keep the track and decide nothing here -- there is no
        //   position to exit and one entry is already on its way. Once it has
        //   rested `MAX_ENTRY_REST_BARS` bars -- measured from the broker's own
        //   submission time, so a restart cannot reset it -- emit `CancelEntry`
        //   (again on every later bar it still works) so a stale GTC entry
        //   cannot hold the symbol forever.
        // - Our entry just VANISHED with no position showing: one bar of grace.
        //   It may have filled with the positions read not yet caught up; a
        //   cancelled, expired or rejected entry costs one bar of delay, a
        //   lagging fill would have cost a doubled position.
        // - The working orders are UNKNOWN (the read failed): do not enter on
        //   a guess, and keep any track. A symbol WITH a position is
        //   unaffected -- its exits never wait on this read.
        // - Otherwise the ordinary reconciliation below, so a strategy whose
        //   entry the broker let go is never stuck.
        let ctx_position = ctx.positions.iter().find(|p| p.symbol == symbol);
        let flat = if ctx_position.is_some() {
            state.entry_pending = false;
            Flat::Free
        } else {
            match ctx.working_orders {
                None => Flat::Unknown,
                Some(working) => {
                    let oldest_entry = working
                        .iter()
                        .filter(|o| o.symbol == symbol && o.side == entry_side)
                        .map(|o| o.submitted_ns)
                        .min();
                    match oldest_entry {
                        Some(submitted_ns) => {
                            state.entry_pending = true;
                            Flat::EntryWorking(bars_rested(
                                bar.ts_ns,
                                self.bar_width_ns,
                                submitted_ns,
                            ))
                        }
                        None if state.entry_pending => {
                            state.entry_pending = false;
                            Flat::Grace
                        }
                        None => Flat::Free,
                    }
                }
            }
        };
        let mut just_appeared_from_ctx = false;
        if flat != Flat::Free {
            // Nothing to reconcile until the broker settles it.
        } else if ctx_position.is_none() && state.position_track.is_some() {
            state.position_track = None;
        } else if let Some(pos) = ctx_position {
            if state.position_track.is_none() {
                // Mirror the entry arm's `PositionTrack` construction, but
                // sourced from the ctx position: entry_price is the real
                // average entry (not bar.close), bars_held resets to 0
                // (true holding age is unknown — the safe, documented
                // choice), and trailing_high is conservative (we didn't
                // observe any peak before this bar).
                state.position_track = Some(PositionTrack {
                    entry_price: pos.avg_price,
                    bars_held: 0,
                    // Conservative starting extreme: the running max close for
                    // a long (so a trailing stop can't fire on an unobserved
                    // past peak), the running min close for a short.
                    trailing_extreme: match self.side {
                        Side::Long => pos.avg_price.max(bar.close),
                        Side::Short => pos.avg_price.min(bar.close),
                    },
                    // Its entry ATR is unknown: the spec's percents, which are
                    // never nearer than its ATR legs (see `PositionTrack`).
                    overrides: ExitOverride::default(),
                });
                just_appeared_from_ctx = true;
            }
        }

        let realized_vol_pct = match state.realized_vol.as_mut() {
            Some(rv) => rv.update(bar.close, bar.ts_ns),
            None => None,
        };
        // Like the signals, the ATR window takes this bar before any decision
        // reads it: an entry on this close is sized off an ATR that includes it.
        if let Some(a) = atr {
            state.push_atr_bar(bar, a.period);
        }

        state.entry_block = None;
        let mut entry_flags = Vec::with_capacity(state.signals.len());
        let mut exit_flags = Vec::with_capacity(state.signals.len());
        state.last_states.clear();
        for signal in state.signals.iter_mut() {
            let s = signal.update(bar, ctx);
            entry_flags.push(s.entry);
            exit_flags.push(s.exit);
            state.last_states.push(s);
        }
        let combined_entry = combine(self.entry_rule, &entry_flags);
        // Design: "exit-signal: any signal's exit flag true (OR — regardless
        // of the entry rule; exits are protective)". Unlike entry, exit never
        // goes through `combine`/`entry_rule` (AllSignals/AnySignal) — a
        // single signal's exit must always be able to fire, since exits
        // protect capital and must not be gated behind every other signal
        // also agreeing to exit.
        let combined_exit = exit_flags.iter().any(|&e| e);

        match state.position_track.as_mut() {
            // Indicators advanced above; positions and entries wait for the
            // broker. `bars_held` counts bars actually held, from the fill.
            _ if matches!(flat, Flat::EntryWorking(rested) if rested >= MAX_ENTRY_REST_BARS) => {
                intents.push(Intent::CancelEntry {
                    symbol: symbol.to_string(),
                    side: self.side,
                });
            }
            _ if flat != Flat::Free => {
                if combined_entry {
                    state.entry_block = match flat {
                        Flat::EntryWorking(_) => Some(EntryBlock::EntryWorking),
                        Flat::Grace => Some(EntryBlock::Grace),
                        Flat::Unknown => Some(EntryBlock::WorkingOrdersUnknown),
                        Flat::Free => None,
                    };
                }
            }
            Some(_) if just_appeared_from_ctx => {
                // This bar is the first time we've observed the position
                // (reconciliation just initialized `track` above) — treat
                // it like a self-initiated entry's own bar: no bars_held
                // increment and no exit evaluation until the next bar, so
                // we don't double-count the init bar or exit on stale data
                // computed before tracking existed.
            }
            Some(track) => {
                track.bars_held += 1;
                track.trailing_extreme = match self.side {
                    Side::Long => track.trailing_extreme.max(bar.close),
                    Side::Short => track.trailing_extreme.min(bar.close),
                };
                if let Some(reason) =
                    evaluate_exit(&self.exit_params, track, bar, combined_exit, self.side)
                {
                    intents.push(Intent::Exit {
                        symbol: symbol.to_string(),
                        reason,
                    });
                    state.position_track = None;
                }
            }
            None => {
                // `None` = an ATR spec whose ATR is not computable yet: no entry
                // without the geometry the spec was written for.
                let overrides = match atr {
                    None => Some(ExitOverride::default()),
                    Some(a) => {
                        resolve_overrides(&self.exit_params, &a, state.atr(a.period), bar.close)
                    }
                };
                if !combined_entry {
                    // Nothing to enter.
                } else if let Some(overrides) = overrides {
                    if let Some(fraction) = target_fraction(&self.sizing, realized_vol_pct) {
                        let exposure = existing_gross_exposure(ctx.positions, ctx.equity);
                        let open_count = open_position_count(ctx, entry_side, &pending_elsewhere);
                        if let Some(limit) =
                            entry_limit(&self.risk_params, open_count, exposure, fraction)
                        {
                            state.entry_block = Some(EntryBlock::Limit(limit));
                        } else {
                            intents.push(Intent::Enter {
                                symbol: symbol.to_string(),
                                side: self.side,
                                target_fraction: fraction,
                                exit_override: overrides,
                            });
                            state.position_track = Some(PositionTrack {
                                entry_price: bar.close,
                                bars_held: 0,
                                trailing_extreme: bar.close,
                                overrides,
                            });
                            state.entry_pending = true;
                        }
                    } else {
                        state.entry_block = Some(EntryBlock::NoSize);
                    }
                } else {
                    state.entry_block = Some(EntryBlock::AtrNotReady);
                }
            }
        }

        intents
    }
}

/// Validate and convert `exit.atr`. Bounds mirror the v0.2 schema, which a
/// spec built in code (not parsed) never passed through.
fn atr_params(a: &contracts::spec::AtrExit) -> Result<AtrParams, EngineError> {
    if !(2..=100).contains(&a.period) {
        return Err(EngineError::InvalidSpec(format!(
            "exit.atr.period must be in [2, 100], got {}",
            a.period
        )));
    }
    let mult = |field: &str, v: Option<f64>| -> Result<Option<Decimal>, EngineError> {
        let Some(v) = v else { return Ok(None) };
        let d = crate::f64_to_decimal(field, v)?;
        if d <= Decimal::ZERO {
            return Err(EngineError::InvalidSpec(format!(
                "{field} must be positive, got {v}"
            )));
        }
        Ok(Some(d))
    };
    let params = AtrParams {
        period: a.period as usize,
        stop_loss_mult: mult("exit.atr.stop_loss_mult", a.stop_loss_mult)?,
        take_profit_mult: mult("exit.atr.take_profit_mult", a.take_profit_mult)?,
        trailing_stop_mult: mult("exit.atr.trailing_stop_mult", a.trailing_stop_mult)?,
    };
    if params.stop_loss_mult.is_none()
        && params.take_profit_mult.is_none()
        && params.trailing_stop_mult.is_none()
    {
        return Err(EngineError::InvalidSpec(
            "exit.atr sets no multiple; remove it or set one".into(),
        ));
    }
    Ok(params)
}

/// The spec's id for a signal.
fn signal_id(signal: &contracts::spec::Signal) -> String {
    use contracts::spec::Signal as S;
    match signal {
        S::SmaCross { id, .. }
        | S::RsiThreshold { id, .. }
        | S::ZscoreReversion { id, .. }
        | S::NewsSentiment { id, .. }
        | S::FundingRateExtreme { id, .. } => id.clone(),
    }
}

/// Positions toward `max_positions`: every position in the context (the
/// caller supplies this strategy's own: F-51), plus every OTHER
/// symbol with an entry of ours still working or still pending (decided, not
/// yet a position) (#154) -- otherwise a multi-symbol universe could open past
/// its cap while fills are slow or a read lags. Its notional is unknown until
/// it fills, so gross exposure still counts only positions.
fn open_position_count(ctx: &EvalCtx, entry_side: OrderSide, pending_elsewhere: &[String]) -> u32 {
    let mut in_flight: Vec<&str> = ctx
        .working_orders
        .unwrap_or_default()
        .iter()
        .filter(|o| o.side == entry_side)
        .map(|o| o.symbol.as_str())
        .chain(pending_elsewhere.iter().map(String::as_str))
        .filter(|s| !ctx.positions.iter().any(|p| p.symbol == *s))
        .collect();
    in_flight.sort_unstable();
    in_flight.dedup();
    (ctx.positions.len() + in_flight.len()) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ExitReason, Position, WorkingOrder};
    use contracts::spec::{
        DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule,
        Signal as SpecSignal, Sizing, SpecAssetClass, Timeframe, Universe, UniverseStatic,
    };
    use proptest::prelude::*;

    /// Single SmaCross(1,2) signal, 5% stop, FixedFraction 25% sizing —
    /// deliberately minimal so hand-computed test sequences stay tractable.
    fn sample_spec() -> StrategySpec {
        StrategySpec {
            spec_version: "0.1".to_string(),
            id: "test-sma-cross".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![SpecSignal::SmaCross {
                id: "fast_slow".to_string(),
                fast: 1,
                slow: 2,
            }],
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: Exit {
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

    fn bar(close: i64, ts_ns: i64) -> Bar {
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

    fn healthy_ctx(positions: &[Position]) -> EvalCtx<'_> {
        EvalCtx {
            positions,
            working_orders: Some(&[]),
            equity: Decimal::from(100_000),
            day_start_equity: Decimal::from(100_000),
            peak_equity: Decimal::from(100_000),
            news: None,
            funding: None,
        }
    }

    // --- warm: indicators only, never position tracking (#84, #87) ---

    const DAY: i64 = 86_400_000_000_000;

    fn pos(avg: i64) -> Vec<Position> {
        vec![Position {
            symbol: "AAPL.US".into(),
            qty: Decimal::ONE,
            avg_price: Decimal::from(avg),
        }]
    }

    /// #84(c). Replaying history used to go through `on_bar` with an empty
    /// position context. A rising replay fires the entry arm and leaves a
    /// PHANTOM track at a replayed close, so the first live bar -- whose ctx
    /// really does hold a position -- skipped reconciliation and ran the stop
    /// against the replayed price instead of the real average entry.
    #[test]
    fn warming_never_opens_a_position_track() {
        let mut spec = sample_spec();
        spec.exit.take_profit_pct = Some(10.0);
        let mut interp = Interpreter::new(&spec, Side::Long).unwrap();
        // 10, 10, 12 fires the SmaCross(1,2) entry on the third bar.
        for (i, close) in [10, 10, 12].into_iter().enumerate() {
            interp.warm("AAPL.US", &bar(close, i as i64 * DAY));
        }
        let held = pos(50);
        // First live bar: the position is adopted from ctx at avg 50, no entry.
        let first = interp.on_bar("AAPL.US", &bar(51, 3 * DAY), &healthy_ctx(&held));
        assert!(first.is_empty(), "{first:?}");
        // Rising, so no exit cross, and below the REAL 10% target of 55. A
        // phantom entry at 12 puts the target at 13.2 and exits right here.
        let second = interp.on_bar("AAPL.US", &bar(54, 4 * DAY), &healthy_ctx(&held));
        assert!(
            second.is_empty(),
            "take-profit ran against a replayed price: {second:?}"
        );
        let third = interp.on_bar("AAPL.US", &bar(56, 5 * DAY), &healthy_ctx(&held));
        assert!(
            matches!(third.as_slice(), [Intent::Exit { .. }]),
            "{third:?}"
        );
    }

    /// #84(b). A position this engine is tracking must survive warm bars: the
    /// old neutral-ctx path dropped the track, so the next live bar re-adopted
    /// it with `bars_held = 0` and a time stop fired a bar late.
    #[test]
    fn warming_never_drops_a_tracked_position() {
        let mut spec = sample_spec();
        spec.exit.time_stop_bars = Some(3);
        let mut interp = Interpreter::new(&spec, Side::Long).unwrap();
        let none: Vec<Position> = vec![];
        interp.on_bar("AAPL.US", &bar(10, 0), &healthy_ctx(&none));
        interp.on_bar("AAPL.US", &bar(10, DAY), &healthy_ctx(&none));
        let entered = interp.on_bar("AAPL.US", &bar(12, 2 * DAY), &healthy_ctx(&none));
        assert!(
            matches!(entered.as_slice(), [Intent::Enter { .. }]),
            "{entered:?}"
        );

        interp.warm("AAPL.US", &bar(12, 3 * DAY));

        let held = pos(12);
        let mut exits_on = None;
        for n in 1..=4 {
            let out = interp.on_bar("AAPL.US", &bar(12, (3 + n) * DAY), &healthy_ctx(&held));
            if matches!(out.as_slice(), [Intent::Exit { .. }]) {
                exits_on = Some(n);
                break;
            }
        }
        assert_eq!(
            exits_on,
            Some(3),
            "time stop must count from the real entry"
        );
    }

    #[test]
    fn new_rejects_a_spec_with_no_signals() {
        let mut spec = sample_spec();
        spec.signals.clear();
        assert!(Interpreter::new(&spec, Side::Long).is_err());
    }

    // --- ATR-multiple exits (D2) ---

    /// A bar whose high and low sit `range` either side of its close.
    fn ranged(close: i64, ts_ns: i64) -> Bar {
        let c = Decimal::from(close);
        Bar {
            high: c + Decimal::ONE,
            low: c - Decimal::ONE,
            ..bar(close, ts_ns)
        }
    }

    fn ranged_dec(close: Decimal, ts_ns: i64) -> Bar {
        Bar {
            open: close,
            high: close + Decimal::ONE,
            low: close - Decimal::ONE,
            close,
            volume: Decimal::ONE,
            ts_ns,
        }
    }

    /// `sample_spec` with ATR(2) legs: a window of 9 bars. Multiples are exact
    /// binary fractions so the expected levels can be written exactly.
    fn atr_spec() -> StrategySpec {
        let mut spec = sample_spec();
        spec.exit.take_profit_pct = Some(5.0);
        spec.exit.atr = Some(contracts::spec::AtrExit {
            period: 2,
            stop_loss_mult: Some(0.125),
            take_profit_mult: Some(0.5),
            trailing_stop_mult: None,
        });
        spec
    }

    /// Eight flat bars at 10 (true range 2) then a 12 that fires the
    /// SmaCross(1,2) entry with true range 3. ATR(2) over the nine bars:
    /// seeded at 2, then (2 + 3) / 2 = 2.5 on the last — 2.5 / 12 of the close.
    const ATR_BARS: usize = 9;

    fn atr_run_bar(i: usize) -> Bar {
        ranged(if i == ATR_BARS - 1 { 12 } else { 10 }, i as i64 * DAY)
    }

    /// The legs the entry on bar 9 resolves to: the stop is 0.125 x 2.5 / 12
    /// of the close (inside the 5% bound); the 0.5x target would be 10.4%, so
    /// the 5% bound is the target.
    fn expected_atr_override() -> ExitOverride {
        let atr_pct = Decimal::from(250) / Decimal::from(12);
        ExitOverride {
            stop_loss_pct: Some(Decimal::new(125, 3) * atr_pct),
            take_profit_pct: Some(Decimal::from(5)),
            trailing_stop_pct: None,
        }
    }

    #[test]
    fn an_atr_entry_carries_the_legs_it_resolved() {
        let mut interp = Interpreter::new(&atr_spec(), Side::Long).unwrap();
        let none: Vec<Position> = vec![];
        let mut last = Vec::new();
        for i in 0..ATR_BARS {
            last = interp.on_bar("AAPL.US", &atr_run_bar(i), &healthy_ctx(&none));
        }
        match last.as_slice() {
            [Intent::Enter { exit_override, .. }] => {
                assert_eq!(*exit_override, expected_atr_override());
            }
            other => panic!("expected one Enter, got {other:?}"),
        }
    }

    /// The same cross on a window too short for the ATR: no entry, because
    /// the spec was written for ATR geometry and there is none yet.
    #[test]
    fn an_atr_spec_does_not_enter_before_its_atr_is_computable() {
        let mut interp = Interpreter::new(&atr_spec(), Side::Long).unwrap();
        let none: Vec<Position> = vec![];
        for (i, close) in [10, 10, 12].into_iter().enumerate() {
            let out = interp.on_bar(
                "AAPL.US",
                &ranged(close, i as i64 * DAY),
                &healthy_ctx(&none),
            );
            assert!(out.is_empty(), "bar {i}: {out:?}");
        }
        // The percent-only spec enters on exactly that cross.
        let mut plain = Interpreter::new(&sample_spec(), Side::Long).unwrap();
        let mut last = Vec::new();
        for (i, close) in [10, 10, 12].into_iter().enumerate() {
            last = plain.on_bar(
                "AAPL.US",
                &ranged(close, i as i64 * DAY),
                &healthy_ctx(&none),
            );
        }
        assert!(
            matches!(last.as_slice(), [Intent::Enter { exit_override, .. }] if exit_override.is_empty()),
            "{last:?}"
        );
    }

    /// Warm-up fills the ATR window, so a live runner seeded with history
    /// decides the first live bar exactly as the backtest does.
    #[test]
    fn warming_fills_the_atr_window() {
        let mut interp = Interpreter::new(&atr_spec(), Side::Long).unwrap();
        for i in 0..ATR_BARS - 1 {
            interp.warm("AAPL.US", &atr_run_bar(i));
        }
        let none: Vec<Position> = vec![];
        let out = interp.on_bar("AAPL.US", &atr_run_bar(ATR_BARS - 1), &healthy_ctx(&none));
        assert!(
            matches!(out.as_slice(), [Intent::Enter { exit_override, .. }] if *exit_override == expected_atr_override()),
            "{out:?}"
        );
    }

    /// The position exits on the stop its entry resolved: 12 x (1 - 2.6041..%)
    /// = 11.6875. Any fall also crosses SmaCross(1,2) down, so every bar below
    /// exits; the REASON says which leg fired. Stop outranks signal, so a
    /// close of 11.6 (inside the spec's own 5% stop of 11.4) is a `StopLoss`
    /// only for the ATR spec, and 11.7 is above the ATR stop.
    #[test]
    fn an_atr_position_stops_at_its_resolved_level() {
        let first_exit = |spec: &StrategySpec, close: Decimal| {
            let mut interp = Interpreter::new(spec, Side::Long).unwrap();
            let none: Vec<Position> = vec![];
            for i in 0..ATR_BARS {
                interp.on_bar("AAPL.US", &atr_run_bar(i), &healthy_ctx(&none));
            }
            let held = pos(12);
            let ts = ATR_BARS as i64 * DAY;
            match interp
                .on_bar("AAPL.US", &ranged_dec(close, ts), &healthy_ctx(&held))
                .as_slice()
            {
                [Intent::Exit { reason, .. }] => *reason,
                other => panic!("expected one Exit, got {other:?}"),
            }
        };
        let mut plain = sample_spec();
        plain.exit.take_profit_pct = Some(5.0);
        let (c117, c116) = (Decimal::new(117, 1), Decimal::new(116, 1));
        assert_eq!(first_exit(&atr_spec(), c116), ExitReason::StopLoss);
        assert_eq!(first_exit(&atr_spec(), c117), ExitReason::Signal);
        assert_eq!(first_exit(&plain, c116), ExitReason::Signal);
    }

    #[test]
    fn new_rejects_an_atr_leg_without_its_percent_bound() {
        let mut spec = atr_spec();
        spec.exit.take_profit_pct = None;
        assert!(Interpreter::new(&spec, Side::Long).is_err());

        let mut spec = atr_spec();
        spec.exit.atr.as_mut().unwrap().trailing_stop_mult = Some(1.0);
        assert!(
            Interpreter::new(&spec, Side::Long).is_err(),
            "no trailing_stop_pct"
        );
        spec.exit.trailing_stop_pct = Some(6.0);
        assert!(Interpreter::new(&spec, Side::Long).is_ok());
    }

    #[test]
    fn new_rejects_a_malformed_atr_block() {
        let mut spec = atr_spec();
        spec.exit.atr.as_mut().unwrap().period = 1;
        assert!(Interpreter::new(&spec, Side::Long).is_err(), "period 1");
        let mut spec = atr_spec();
        spec.exit.atr.as_mut().unwrap().period = 101;
        assert!(Interpreter::new(&spec, Side::Long).is_err(), "period 101");
        let mut spec = atr_spec();
        let a = spec.exit.atr.as_mut().unwrap();
        a.stop_loss_mult = None;
        a.take_profit_mult = None;
        assert!(Interpreter::new(&spec, Side::Long).is_err(), "no multiple");
        let mut spec = atr_spec();
        spec.exit.atr.as_mut().unwrap().stop_loss_mult = Some(-1.0);
        assert!(
            Interpreter::new(&spec, Side::Long).is_err(),
            "negative multiple"
        );
    }

    #[test]
    fn new_rejects_an_out_of_range_stop_loss_pct() {
        let mut spec = sample_spec();
        spec.exit.stop_loss_pct = 150.0;
        assert!(Interpreter::new(&spec, Side::Long).is_err());
    }

    // Short-geometry validation (Interpreter::new, task (d)): the bound that
    // needs (0, 100) moves from stop_loss_pct (long) to take_profit_pct
    // (short), since for a short stop_loss is ADDED to entry (no upper bound
    // needed to stay positive) while take_profit is SUBTRACTED (needs the
    // bound). A short spec built with the long-shaped assumption —
    // take_profit_pct >= 100, which is perfectly valid for a long — must be
    // rejected.
    #[test]
    fn new_rejects_a_short_spec_with_long_shaped_take_profit_geometry() {
        let mut spec = sample_spec();
        spec.exit.take_profit_pct = Some(150.0); // valid for Long, invalid for Short
        assert!(Interpreter::new(&spec, Side::Short).is_err());
    }

    // Symmetric check: the same spec, unchanged, still builds fine as a Long
    // — this task must not regress existing long acceptance.
    #[test]
    fn new_still_accepts_a_valid_long_spec_with_a_large_take_profit_pct() {
        let mut spec = sample_spec();
        spec.exit.take_profit_pct = Some(150.0); // fine for Long: added, no upper bound
        assert!(Interpreter::new(&spec, Side::Long).is_ok());
    }

    // And the inverse: a stop_loss_pct >= 100 is invalid for Long (would
    // drive the stop level to zero/negative) but perfectly valid for Short
    // (the stop is added, not subtracted).
    #[test]
    fn new_accepts_a_short_spec_with_a_stop_loss_pct_over_100() {
        let mut spec = sample_spec();
        spec.exit.stop_loss_pct = 150.0; // invalid for Long, valid for Short
        assert!(Interpreter::new(&spec, Side::Short).is_ok());
    }

    // Bars: 10,10,12,11.4 (day-spaced). fast=1/slow=2 SmaCross crosses above
    // at bar3 (Enter@12, 0.25 fraction) and bar4 hits both the 5% stop
    // (level=11.4) and a simultaneous signal-exit — stop wins (StopLoss).
    #[test]
    fn full_cycle_entry_then_stop_loss_exit_with_priority_over_a_signal_exit() {
        let spec = sample_spec();
        let mut interp = Interpreter::new(&spec, Side::Long).unwrap();
        let no_positions: Vec<Position> = Vec::new();
        let day_ns = 86_400_000_000_000i64;

        let i1 = interp.on_bar("AAPL.US", &bar(10, 0), &healthy_ctx(&no_positions));
        assert_eq!(i1, vec![]);

        let i2 = interp.on_bar("AAPL.US", &bar(10, day_ns), &healthy_ctx(&no_positions));
        assert_eq!(i2, vec![]);

        let i3 = interp.on_bar("AAPL.US", &bar(12, day_ns * 2), &healthy_ctx(&no_positions));
        assert_eq!(
            i3,
            vec![Intent::Enter {
                symbol: "AAPL.US".to_string(),
                side: Side::Long,
                target_fraction: Decimal::new(25, 2),
                exit_override: Default::default(),
            }]
        );

        // Interpreter now believes it holds AAPL.US; feed a matching
        // ctx.positions so reconciliation doesn't reset tracking. Close is
        // exactly 11.4 (the 5% stop level off entry@12) via Decimal::new,
        // not the integer-close bar() helper.
        let held = vec![Position {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(1),
            avg_price: Decimal::from(12),
        }];
        let mut b4 = bar(0, day_ns * 3);
        b4.close = Decimal::new(114, 1);
        let i4 = interp.on_bar("AAPL.US", &b4, &healthy_ctx(&held));
        assert_eq!(
            i4,
            vec![Intent::Exit {
                symbol: "AAPL.US".to_string(),
                reason: ExitReason::StopLoss
            }]
        );
    }

    // --- Short-direction tests (task (a)-(c)) ---
    //
    // Same SmaCross(1,2) crossover as the long fixture above — the entry
    // *signal* is direction-agnostic, only the emitted `Enter.side` and the
    // exit-evaluation direction change. Bars 10,10,12 cross above at bar3
    // (Enter@12, side: Short); bar4 then tests the flipped exit geometry.

    // Task (a): a Short spec's entry emits `Enter { side: Side::Short, .. }`.
    #[test]
    fn short_spec_entry_emits_enter_with_short_side() {
        let spec = sample_spec();
        let mut interp = Interpreter::new(&spec, Side::Short).unwrap();
        let no_positions: Vec<Position> = Vec::new();
        let day_ns = 86_400_000_000_000i64;

        let i1 = interp.on_bar("AAPL.US", &bar(10, 0), &healthy_ctx(&no_positions));
        assert_eq!(i1, vec![]);
        let i2 = interp.on_bar("AAPL.US", &bar(10, day_ns), &healthy_ctx(&no_positions));
        assert_eq!(i2, vec![]);
        let i3 = interp.on_bar("AAPL.US", &bar(12, day_ns * 2), &healthy_ctx(&no_positions));
        assert_eq!(
            i3,
            vec![Intent::Enter {
                symbol: "AAPL.US".to_string(),
                side: Side::Short,
                target_fraction: Decimal::new(25, 2),
                exit_override: Default::default(),
            }]
        );
    }

    // Task (b): a short position exits via StopLoss when price RISES to/
    // through S (S = entry * 1.05 = 12.6, above entry — short geometry).
    #[test]
    fn short_position_exits_via_stop_loss_when_price_rises_to_the_stop() {
        let spec = sample_spec();
        let mut interp = Interpreter::new(&spec, Side::Short).unwrap();
        let no_positions: Vec<Position> = Vec::new();
        let day_ns = 86_400_000_000_000i64;

        interp.on_bar("AAPL.US", &bar(10, 0), &healthy_ctx(&no_positions));
        interp.on_bar("AAPL.US", &bar(10, day_ns), &healthy_ctx(&no_positions));
        let i3 = interp.on_bar("AAPL.US", &bar(12, day_ns * 2), &healthy_ctx(&no_positions));
        assert_eq!(
            i3,
            vec![Intent::Enter {
                symbol: "AAPL.US".to_string(),
                side: Side::Short,
                target_fraction: Decimal::new(25, 2),
                exit_override: Default::default(),
            }]
        );

        let held = vec![Position {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(1),
            avg_price: Decimal::from(12),
        }];
        let mut b4 = bar(0, day_ns * 3);
        b4.close = Decimal::new(126, 1); // 12.6 = 12 * 1.05, the short stop level
        let i4 = interp.on_bar("AAPL.US", &b4, &healthy_ctx(&held));
        assert_eq!(
            i4,
            vec![Intent::Exit {
                symbol: "AAPL.US".to_string(),
                reason: ExitReason::StopLoss
            }]
        );
    }

    // Task (c): a short position exits via TakeProfit when price FALLS to/
    // through T (T = entry * 0.8 = 9.6, below entry — short geometry). Uses
    // a spec with take_profit_pct set (sample_spec's is None by default).
    #[test]
    fn short_position_exits_via_take_profit_when_price_falls_to_the_target() {
        let mut spec = sample_spec();
        spec.exit.take_profit_pct = Some(20.0);
        let mut interp = Interpreter::new(&spec, Side::Short).unwrap();
        let no_positions: Vec<Position> = Vec::new();
        let day_ns = 86_400_000_000_000i64;

        interp.on_bar("AAPL.US", &bar(10, 0), &healthy_ctx(&no_positions));
        interp.on_bar("AAPL.US", &bar(10, day_ns), &healthy_ctx(&no_positions));
        let i3 = interp.on_bar("AAPL.US", &bar(12, day_ns * 2), &healthy_ctx(&no_positions));
        assert_eq!(
            i3,
            vec![Intent::Enter {
                symbol: "AAPL.US".to_string(),
                side: Side::Short,
                target_fraction: Decimal::new(25, 2),
                exit_override: Default::default(),
            }]
        );

        let held = vec![Position {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(1),
            avg_price: Decimal::from(12),
        }];
        let mut b4 = bar(0, day_ns * 3);
        b4.close = Decimal::new(96, 1); // 9.6 = 12 * 0.8, the short take-profit level
        let i4 = interp.on_bar("AAPL.US", &b4, &healthy_ctx(&held));
        assert_eq!(
            i4,
            vec![Intent::Exit {
                symbol: "AAPL.US".to_string(),
                reason: ExitReason::TakeProfit
            }]
        );
    }

    /// Same shape as `sample_spec` but with a `NewsSentiment` signal instead
    /// of `SmaCross`: `NewsSentiment` can fire `entry: true` on the very
    /// first bar (no warm-up lookback), which is what this regression test
    /// needs to prove an entry is suppressed on bar 1.
    fn news_sentiment_spec() -> StrategySpec {
        let mut spec = sample_spec();
        spec.data = vec![DataFeed::Bars1m, DataFeed::NewsSentiment];
        spec.signals = vec![SpecSignal::NewsSentiment {
            id: "sentiment".to_string(),
            min_score: 0.5,
            lookback_hours: None,
        }];
        spec
    }

    // Restart / externally-opened-position scenario: a fresh Interpreter's
    // very first `on_bar` call already sees the symbol in `ctx.positions`
    // (avg_price=100) while entry conditions (news score above threshold)
    // would fire an Enter if the interpreter believed itself flat.
    // Reconciliation must initialize exit-tracking from the ctx position
    // instead, so (1) no duplicate Enter is emitted, and (2) a later bar
    // that breaches the 5% stop (level=95 off entry_price=100) emits
    // Exit{StopLoss} — proving the position is exit-tracked, not re-entered.
    #[test]
    fn externally_open_position_is_tracked_not_re_entered() {
        let spec = news_sentiment_spec();
        let mut interp = Interpreter::new(&spec, Side::Long).unwrap();
        let day_ns = 86_400_000_000_000i64;

        let already_open = vec![Position {
            symbol: "AAPL.US".to_string(),
            qty: Decimal::from(1),
            avg_price: Decimal::from(100),
        }];
        let mut ctx1 = healthy_ctx(&already_open);
        ctx1.news = Some(crate::NewsInput {
            score: Decimal::new(9, 1), // 0.9 >= min_score 0.5: would Enter if flat
            ts_ns: 0,
        });

        // Bar 1: symbol already present in ctx.positions on the very first
        // call this Interpreter has ever seen. Must NOT re-enter.
        let i1 = interp.on_bar("AAPL.US", &bar(100, 0), &ctx1);
        assert_eq!(i1, vec![]);

        // Bar 2: close breaches the 5% stop off entry_price=100 (level=95).
        // Tracking must have been initialized from the ctx position's
        // avg_price on bar 1, so the exit path — not the entry path — runs
        // here and emits StopLoss.
        let ctx2 = healthy_ctx(&already_open);
        let mut b2 = bar(0, day_ns);
        b2.close = Decimal::from(94);
        let i2 = interp.on_bar("AAPL.US", &b2, &ctx2);
        assert_eq!(
            i2,
            vec![Intent::Exit {
                symbol: "AAPL.US".to_string(),
                reason: ExitReason::StopLoss,
            }]
        );
    }

    // --- #154: an entry still working at the broker is not a closed position ---

    /// RsiThreshold(period 2, enter below 30): LEVEL-triggered, so the entry
    /// flag stays true on every bar that keeps falling -- the shape that made
    /// a slow fill enter again.
    fn rsi_spec() -> StrategySpec {
        let mut spec = sample_spec();
        spec.signals = vec![SpecSignal::RsiThreshold {
            id: "rsi".to_string(),
            period: 2,
            enter_below: 30.0,
            exit_above: None,
        }];
        spec
    }

    fn ctx_with<'a>(positions: &'a [Position], working: &'a [WorkingOrder]) -> EvalCtx<'a> {
        EvalCtx {
            working_orders: Some(working),
            ..healthy_ctx(positions)
        }
    }

    /// Submitted at the close of the day-2 bar, where `rsi_entered` enters.
    fn working(symbol: &str, side: OrderSide) -> Vec<WorkingOrder> {
        working_since(symbol, side, 3 * DAY)
    }

    fn working_since(symbol: &str, side: OrderSide, submitted_ns: i64) -> Vec<WorkingOrder> {
        vec![WorkingOrder {
            symbol: symbol.to_string(),
            side,
            submitted_ns,
        }]
    }

    fn enter(side: Side) -> Intent {
        Intent::Enter {
            symbol: "AAPL.US".to_string(),
            side,
            target_fraction: Decimal::new(25, 2),
            exit_override: Default::default(),
        }
    }

    /// `readings` reports, per signal and under its spec id, the flags the
    /// last `on_bar` decided on and what the signal computed.
    #[test]
    fn readings_report_the_last_decision_per_signal() {
        let mut interp = Interpreter::new(&rsi_spec(), Side::Long).unwrap();
        assert!(interp.readings("AAPL.US").is_empty(), "nothing decided yet");
        let none: Vec<Position> = Vec::new();
        interp.on_bar("AAPL.US", &bar(20, 0), &healthy_ctx(&none));
        assert_eq!(
            interp.readings("AAPL.US"),
            vec![SignalReading {
                id: "rsi".to_string(),
                entry: false,
                exit: false,
                reading: Reading::NotReady,
            }]
        );
        interp.on_bar("AAPL.US", &bar(19, DAY), &healthy_ctx(&none));
        let intents = interp.on_bar("AAPL.US", &bar(18, 2 * DAY), &healthy_ctx(&none));
        assert_eq!(intents, vec![enter(Side::Long)]);
        let readings = interp.readings("AAPL.US");
        assert_eq!(readings.len(), 1);
        assert!(readings[0].entry && !readings[0].exit);
        assert!(
            matches!(readings[0].reading, Reading::Rsi { value, .. } if value == Decimal::ZERO),
            "{:?}",
            readings[0].reading
        );
        assert!(interp.readings("MSFT.US").is_empty());
    }

    /// Feed 20, 19, 18 flat: RSI(2) reaches 0 on the third bar and enters.
    fn rsi_entered(interp: &mut Interpreter, side: Side) {
        let none: Vec<Position> = Vec::new();
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(20, 0), &healthy_ctx(&none)),
            vec![]
        );
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(19, DAY), &healthy_ctx(&none)),
            vec![]
        );
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(18, 2 * DAY), &healthy_ctx(&none)),
            vec![enter(side)]
        );
    }

    #[test]
    fn an_entry_still_working_at_the_broker_is_not_entered_again_154() {
        let mut interp = Interpreter::new(&rsi_spec(), Side::Long).unwrap();
        rsi_entered(&mut interp, Side::Long);

        // The entry rests unfilled: no position, our buy still open. RSI is
        // still 0, so before #154 this entered again on every such bar.
        let none: Vec<Position> = Vec::new();
        let open_buy = working("AAPL.US", OrderSide::Buy);
        for i in 3..6 {
            let intents = interp.on_bar(
                "AAPL.US",
                &bar(20 - i, i * DAY),
                &ctx_with(&none, &open_buy),
            );
            assert_eq!(
                intents,
                vec![],
                "bar {i}: entered again while the entry was working"
            );
        }
    }

    #[test]
    fn an_entry_the_broker_let_go_can_be_entered_again_after_one_bar_of_grace() {
        let mut interp = Interpreter::new(&rsi_spec(), Side::Long).unwrap();
        rsi_entered(&mut interp, Side::Long);
        let none: Vec<Position> = Vec::new();
        let open_buy = working("AAPL.US", OrderSide::Buy);
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(17, 3 * DAY), &ctx_with(&none, &open_buy)),
            vec![]
        );

        // Gone from the broker's open orders with no position behind it. It may
        // have FILLED with the positions read not caught up yet, so the first
        // such bar enters nothing...
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(16, 4 * DAY), &healthy_ctx(&none)),
            vec![]
        );
        // ...and the next is free again: cancelled, expired or rejected, the
        // strategy is never stuck.
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(15, 5 * DAY), &healthy_ctx(&none)),
            vec![enter(Side::Long)]
        );
    }

    /// The fill/position race (#154 review): an entry filled before the
    /// working-orders read but not yet in the positions read shows neither.
    /// One bar of grace keeps it from being entered twice.
    #[test]
    fn a_fill_the_positions_read_has_not_caught_up_with_is_not_entered_again() {
        let mut interp = Interpreter::new(&rsi_spec(), Side::Long).unwrap();
        rsi_entered(&mut interp, Side::Long);
        let none: Vec<Position> = Vec::new();
        // Filled; neither read shows it this bar.
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(17, 3 * DAY), &healthy_ctx(&none)),
            vec![]
        );
        // The position shows up and is tracked -- its stop runs from here.
        let held = pos(18);
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(18, 4 * DAY), &healthy_ctx(&held)),
            vec![]
        );
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(17, 5 * DAY), &healthy_ctx(&held)),
            vec![Intent::Exit {
                symbol: "AAPL.US".to_string(),
                reason: ExitReason::StopLoss,
            }]
        );
    }

    /// A GTC entry that never fills must not hold its symbol forever (#154
    /// review): after `MAX_ENTRY_REST_BARS` bars resting, cancel it -- again
    /// each bar it still works -- then free the symbol once it is gone.
    #[test]
    fn a_stale_resting_entry_is_cancelled_after_the_bound_and_the_symbol_frees() {
        let mut interp = Interpreter::new(&rsi_spec(), Side::Long).unwrap();
        rsi_entered(&mut interp, Side::Long);
        let none: Vec<Position> = Vec::new();
        let open_buy = working("AAPL.US", OrderSide::Buy);
        let cancel = vec![Intent::CancelEntry {
            symbol: "AAPL.US".to_string(),
            side: Side::Long,
        }];
        let mut day = 3;
        let mut close = 17;
        for rested in 1..MAX_ENTRY_REST_BARS {
            assert_eq!(
                interp.on_bar(
                    "AAPL.US",
                    &bar(close, day * DAY),
                    &ctx_with(&none, &open_buy)
                ),
                vec![],
                "rested {rested} bars"
            );
            day += 1;
            close -= 1;
        }
        assert_eq!(
            interp.on_bar(
                "AAPL.US",
                &bar(close, day * DAY),
                &ctx_with(&none, &open_buy)
            ),
            cancel,
            "abandoned at the bound"
        );
        // The cancel has not taken yet: retried.
        assert_eq!(
            interp.on_bar(
                "AAPL.US",
                &bar(close, (day + 1) * DAY),
                &ctx_with(&none, &open_buy)
            ),
            cancel
        );
        // Gone: one bar of grace, then free.
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(close, (day + 2) * DAY), &healthy_ctx(&none)),
            vec![]
        );
        assert_eq!(
            interp.on_bar(
                "AAPL.US",
                &bar(close - 1, (day + 3) * DAY),
                &healthy_ctx(&none)
            ),
            vec![enter(Side::Long)]
        );
    }

    /// #154 second review: the bound survives a bot-runtime restart. The
    /// entry was submitted at the close of day 2 and has rested 2 bars when
    /// the process restarts; a fresh interpreter -- no memory of it at all --
    /// still abandons it at day 7, its 5th bar, exactly as an unrestarted one
    /// would. A counter in memory restarted at 0 and would wait until day 11.
    #[test]
    fn a_restart_mid_rest_still_abandons_the_entry_at_the_right_bar() {
        let none: Vec<Position> = Vec::new();
        let open_buy = working("AAPL.US", OrderSide::Buy);
        let cancel = vec![Intent::CancelEntry {
            symbol: "AAPL.US".to_string(),
            side: Side::Long,
        }];

        let mut before = Interpreter::new(&rsi_spec(), Side::Long).unwrap();
        rsi_entered(&mut before, Side::Long);
        for day in [3, 4] {
            assert_eq!(
                before.on_bar(
                    "AAPL.US",
                    &bar(20 - day, day * DAY),
                    &ctx_with(&none, &open_buy)
                ),
                vec![]
            );
        }

        let mut restarted = Interpreter::new(&rsi_spec(), Side::Long).unwrap();
        for day in [5, 6] {
            assert_eq!(
                restarted.on_bar(
                    "AAPL.US",
                    &bar(20 - day, day * DAY),
                    &ctx_with(&none, &open_buy)
                ),
                vec![],
                "day {day}"
            );
        }
        assert_eq!(
            restarted.on_bar("AAPL.US", &bar(13, 7 * DAY), &ctx_with(&none, &open_buy)),
            cancel,
            "abandoned at its 5th bar despite the restart"
        );
    }

    #[test]
    fn bars_rested_counts_closed_bars_since_submission() {
        let m = 60_000_000_000i64;
        // Decided on the bar starting at 0, submitted exactly at its close.
        assert_eq!(bars_rested(m, m, m), 1, "the next bar's close");
        assert_eq!(bars_rested(5 * m, m, m), 5);
        // Live latency: submitted a few seconds after the close, and the bar
        // reaching the runtime late, still count the same bar.
        assert_eq!(bars_rested(m, m, m + 3_000_000_000), 1);
        assert_eq!(bars_rested(5 * m, m, m + 29_000_000_000), 5);
        // A bar that closed at or before submission has rested nothing.
        assert_eq!(bars_rested(0, m, m), 0);
        assert_eq!(bars_rested(-10 * m, m, m), 0);
        // No timeframe: never abandons.
        assert_eq!(bars_rested(10 * m, 0, 0), 0);
        // Saturating, never a panic.
        assert!(bars_rested(i64::MAX, m, i64::MIN) >= 0);
    }

    /// The working-orders read failed (#154 review). A held position's exits
    /// must not wait on it; a flat symbol must not enter on the guess.
    #[test]
    fn unknown_working_orders_never_delay_an_exit_and_never_enter() {
        fn unknown(positions: &[Position]) -> EvalCtx<'_> {
            EvalCtx {
                working_orders: None,
                ..healthy_ctx(positions)
            }
        }
        // Held: the stop fires exactly as with a successful read.
        let mut held_interp = Interpreter::new(&rsi_spec(), Side::Long).unwrap();
        let held = pos(18);
        assert_eq!(
            held_interp.on_bar("AAPL.US", &bar(18, 0), &unknown(&held)),
            vec![]
        );
        assert_eq!(
            held_interp.on_bar("AAPL.US", &bar(17, DAY), &unknown(&held)),
            vec![Intent::Exit {
                symbol: "AAPL.US".to_string(),
                reason: ExitReason::StopLoss,
            }]
        );

        // Flat, entry flag true every bar: nothing is entered while unknown,
        // and the first readable bar enters.
        let mut flat_interp = Interpreter::new(&rsi_spec(), Side::Long).unwrap();
        let none: Vec<Position> = Vec::new();
        for (i, close) in [20, 19, 18, 17].into_iter().enumerate() {
            assert_eq!(
                flat_interp.on_bar("AAPL.US", &bar(close, i as i64 * DAY), &unknown(&none)),
                vec![],
                "bar {i}"
            );
        }
        assert_eq!(
            flat_interp.on_bar("AAPL.US", &bar(16, 4 * DAY), &healthy_ctx(&none)),
            vec![enter(Side::Long)]
        );
    }

    /// An entry decided on another symbol this very minute holds a slot even
    /// when a (cached, lagging) working-orders read does not list it yet.
    #[test]
    fn an_entry_just_decided_elsewhere_holds_a_slot_before_any_read_lists_it() {
        let mut spec = rsi_spec();
        spec.risk.max_positions = 1;
        let mut interp = Interpreter::new(&spec, Side::Long).unwrap();
        let none: Vec<Position> = Vec::new();
        let mut entries = Vec::new();
        for (i, close) in [20, 19, 18].into_iter().enumerate() {
            for symbol in ["MSFT.US", "AAPL.US"] {
                entries.extend(
                    interp
                        .on_bar(symbol, &bar(close, i as i64 * DAY), &healthy_ctx(&none))
                        .into_iter()
                        .filter(|intent| matches!(intent, Intent::Enter { .. })),
                );
            }
        }
        assert_eq!(entries.len(), 1, "{entries:?}");
    }

    #[test]
    fn a_working_entry_found_after_a_restart_is_not_entered_again() {
        // A fresh process knows nothing it decided before; the broker does.
        let mut interp = Interpreter::new(&rsi_spec(), Side::Long).unwrap();
        let none: Vec<Position> = Vec::new();
        let open_buy = working("AAPL.US", OrderSide::Buy);
        for (i, close) in [20, 19, 18, 17].into_iter().enumerate() {
            let intents = interp.on_bar(
                "AAPL.US",
                &bar(close, i as i64 * DAY),
                &ctx_with(&none, &open_buy),
            );
            assert_eq!(intents, vec![], "bar {i}");
        }
    }

    #[test]
    fn an_entry_in_flight_exits_nothing_and_its_fill_is_tracked_from_then() {
        let mut spec = rsi_spec();
        spec.exit.stop_loss_pct = 5.0; // stop 17.1 off the 18 decision close
        let mut interp = Interpreter::new(&spec, Side::Long).unwrap();
        rsi_entered(&mut interp, Side::Long);

        // Far below the stop while still unfilled: there is no position to
        // exit, so nothing is emitted (an Exit here would close nothing).
        let none: Vec<Position> = Vec::new();
        let open_buy = working("AAPL.US", OrderSide::Buy);
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(10, 3 * DAY), &ctx_with(&none, &open_buy)),
            vec![]
        );

        // It fills; the next bar breaches the stop and the exit arm runs.
        let held = pos(18);
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(18, 4 * DAY), &healthy_ctx(&held)),
            vec![]
        );
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(17, 5 * DAY), &healthy_ctx(&held)),
            vec![Intent::Exit {
                symbol: "AAPL.US".to_string(),
                reason: ExitReason::StopLoss,
            }]
        );
    }

    #[test]
    fn a_partially_filled_entry_is_a_position_and_is_not_entered_again() {
        let mut interp = Interpreter::new(&rsi_spec(), Side::Long).unwrap();
        rsi_entered(&mut interp, Side::Long);
        let part = vec![Position {
            symbol: "AAPL.US".into(),
            qty: Decimal::new(4, 1),
            avg_price: Decimal::from(18),
        }];
        let open_buy = working("AAPL.US", OrderSide::Buy);
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(18, 3 * DAY), &ctx_with(&part, &open_buy)),
            vec![]
        );
        // The part that filled is exit-tracked like any position.
        assert_eq!(
            interp.on_bar("AAPL.US", &bar(17, 4 * DAY), &ctx_with(&part, &open_buy)),
            vec![Intent::Exit {
                symbol: "AAPL.US".to_string(),
                reason: ExitReason::StopLoss,
            }]
        );
    }

    #[test]
    fn a_working_order_on_the_reducing_side_is_not_an_entry_in_flight() {
        // A long's sell is a stop or an exit, never its entry: resting through
        // the falling bars, it does not hold the entry back.
        let mut interp = Interpreter::new(&rsi_spec(), Side::Long).unwrap();
        let none: Vec<Position> = Vec::new();
        let open_sell = working("AAPL.US", OrderSide::Sell);
        let intents: Vec<Vec<Intent>> = [20, 19, 18]
            .into_iter()
            .enumerate()
            .map(|(i, close)| {
                interp.on_bar(
                    "AAPL.US",
                    &bar(close, i as i64 * DAY),
                    &ctx_with(&none, &open_sell),
                )
            })
            .collect();
        assert_eq!(intents, vec![vec![], vec![], vec![enter(Side::Long)]]);
    }

    #[test]
    fn a_short_entry_in_flight_is_its_sell() {
        let mut spec = rsi_spec();
        spec.exit.take_profit_pct = None;
        let mut interp = Interpreter::new(&spec, Side::Short).unwrap();
        rsi_entered(&mut interp, Side::Short);
        let none: Vec<Position> = Vec::new();
        assert_eq!(
            interp.on_bar(
                "AAPL.US",
                &bar(17, 3 * DAY),
                &ctx_with(&none, &working("AAPL.US", OrderSide::Sell))
            ),
            vec![]
        );
        // A buy is a short's cover, not its entry.
        let mut fresh = Interpreter::new(&spec, Side::Short).unwrap();
        let open_buy = working("AAPL.US", OrderSide::Buy);
        let intents: Vec<Vec<Intent>> = [20, 19, 18]
            .into_iter()
            .enumerate()
            .map(|(i, close)| {
                fresh.on_bar(
                    "AAPL.US",
                    &bar(close, i as i64 * DAY),
                    &ctx_with(&none, &open_buy),
                )
            })
            .collect();
        assert_eq!(intents, vec![vec![], vec![], vec![enter(Side::Short)]]);
    }

    #[test]
    fn an_entry_in_flight_on_another_symbol_counts_toward_max_positions() {
        let mut spec = rsi_spec();
        spec.risk.max_positions = 1;
        let mut interp = Interpreter::new(&spec, Side::Long).unwrap();
        let none: Vec<Position> = Vec::new();
        let msft_buy = working("MSFT.US", OrderSide::Buy);
        let mut last = Vec::new();
        for (i, close) in [20, 19, 18].into_iter().enumerate() {
            last = interp.on_bar(
                "AAPL.US",
                &bar(close, i as i64 * DAY),
                &ctx_with(&none, &msft_buy),
            );
        }
        assert_eq!(
            last,
            vec![],
            "MSFT's working entry already fills the one slot"
        );
        assert_eq!(
            interp.entry_block("AAPL.US"),
            Some(EntryBlock::Limit(EntryLimit::MaxPositions))
        );
        // The next bar has no entry signal, so nothing is blocked.
        interp.on_bar("AAPL.US", &bar(40, 3 * DAY), &ctx_with(&none, &msft_buy));
        assert_eq!(interp.entry_block("AAPL.US"), None);
    }

    // 6-bar fixture over the same sample_spec() (SmaCross(1,2), 5% stop,
    // FixedFraction 25%), hand-computed bar by bar. Regression guard against
    // interpretation drift — any change to indicator math, exit priority,
    // or entry/exit sequencing should be visible as a diff here.
    //
    // b1=10: fast=10,slow=None -> [] (warmup)
    // b2=10: fast=10,slow=10, not above -> []
    // b3=12: fast=12,slow=11, cross above -> Enter@12 (0.25)
    // b4=11.4: stop level=12*0.95=11.4, close<=11.4 -> Exit(StopLoss)
    //          (a simultaneous signal-exit also fires this bar; stop wins)
    // b5=13: fast=13,slow=(11.4+13)/2=12.2, cross above again -> Enter@13 (0.25)
    // b6=20: stop level=13*0.95=12.35, close=20 well above -> still holding -> []
    #[test]
    fn golden_intent_sequence_over_a_fixed_bar_fixture() {
        let spec = sample_spec();
        let mut interp = Interpreter::new(&spec, Side::Long).unwrap();
        let day_ns = 86_400_000_000_000i64;
        let closes = [
            Decimal::from(10),
            Decimal::from(10),
            Decimal::from(12),
            Decimal::new(114, 1), // 11.4
            Decimal::from(13),
            Decimal::from(20),
        ];

        let mut positions: Vec<Position> = Vec::new();
        let mut actual: Vec<Vec<Intent>> = Vec::new();
        for (i, close) in closes.into_iter().enumerate() {
            let mut b = bar(0, day_ns * i as i64);
            b.close = close;
            let intents = interp.on_bar("AAPL.US", &b, &healthy_ctx(&positions));
            apply_intents(&mut positions, &intents, close);
            actual.push(intents);
        }

        assert_eq!(
            actual,
            vec![
                vec![],
                vec![],
                vec![Intent::Enter {
                    symbol: "AAPL.US".to_string(),
                    side: Side::Long,
                    target_fraction: Decimal::new(25, 2),
                    exit_override: Default::default(),
                }],
                vec![Intent::Exit {
                    symbol: "AAPL.US".to_string(),
                    reason: ExitReason::StopLoss
                }],
                vec![Intent::Enter {
                    symbol: "AAPL.US".to_string(),
                    side: Side::Long,
                    target_fraction: Decimal::new(25, 2),
                    exit_override: Default::default(),
                }],
                vec![],
            ]
        );
    }

    /// Shadow position book kept in sync with an interpreter's own emitted
    /// intents, so `ctx.positions` fed back into the next `on_bar` call
    /// never contradicts what the interpreter itself believes.
    fn apply_intents(positions: &mut Vec<Position>, intents: &[Intent], last_close: Decimal) {
        for intent in intents {
            match intent {
                Intent::Enter { symbol, .. } => {
                    positions.push(Position {
                        symbol: symbol.clone(),
                        qty: Decimal::ONE,
                        avg_price: last_close,
                    });
                }
                Intent::Exit { symbol, .. } => {
                    positions.retain(|p| &p.symbol != symbol);
                }
                // The signal_based `Interpreter` under test here never emits `Buy`
                // (only `DcaInterpreter` does — Task 4); no-op, matching `Halt`'s
                // arm, kept only for match exhaustiveness.
                Intent::Buy { .. } => {}
                Intent::Halt { .. } => {}
                // Only emitted while an entry works, which this book never has.
                Intent::CancelEntry { .. } => {}
            }
        }
    }

    proptest! {
        // Determinism: two fresh interpreters fed the identical bar+ctx
        // sequence emit identical intents at every step.
        #[test]
        fn on_bar_is_deterministic(closes in prop::collection::vec(1i64..=1000, 3..12)) {
            let spec = sample_spec();
            let mut interp_a = Interpreter::new(&spec, Side::Long).unwrap();
            let mut interp_b = Interpreter::new(&spec, Side::Long).unwrap();
            let day_ns = 86_400_000_000_000i64;

            let mut positions_a: Vec<Position> = Vec::new();
            let mut positions_b: Vec<Position> = Vec::new();

            for (i, close) in closes.into_iter().enumerate() {
                let close_dec = Decimal::from(close);
                let mut b = bar(0, day_ns * i as i64);
                b.close = close_dec;

                let intents_a = interp_a.on_bar("AAPL.US", &b, &healthy_ctx(&positions_a));
                let intents_b = interp_b.on_bar("AAPL.US", &b, &healthy_ctx(&positions_b));
                prop_assert_eq!(&intents_a, &intents_b);

                apply_intents(&mut positions_a, &intents_a, close_dec);
                apply_intents(&mut positions_b, &intents_b, close_dec);
            }
        }
    }

    proptest! {
        // Totality: on_bar never panics for any bar/ctx, including
        // zero/negative/huge Decimals (rust_decimal's `proptest` feature
        // generates arbitrary Decimal via Decimal::from_parts). Also
        // asserts the two structural invariants: never Enter while already
        // in position, never Exit while flat — tracked via a shadow book
        // kept consistent with what the interpreter itself emitted, so
        // ctx.positions never contradicts the interpreter's own state.
        #[test]
        fn on_bar_never_panics_and_respects_position_invariants(
            bars in prop::collection::vec((any::<Decimal>(), any::<i64>()), 1..20),
            equity in any::<Decimal>(),
            day_start_equity in any::<Decimal>(),
            peak_equity in any::<Decimal>(),
        ) {
            let spec = sample_spec();
            let mut interp = Interpreter::new(&spec, Side::Long).unwrap();
            let mut positions: Vec<Position> = Vec::new();
            let mut in_position = false;

            for (close, ts_ns) in bars {
                let mut b = bar(0, ts_ns);
                b.close = close;
                let ctx = EvalCtx {
                    positions: &positions,
                    working_orders: Some(&[]),
                    equity,
                    day_start_equity,
                    peak_equity,
                    news: None,
                    funding: None,
                };

                let intents = interp.on_bar("AAPL.US", &b, &ctx); // must not panic

                for intent in &intents {
                    match intent {
                        Intent::Enter { .. } => {
                            prop_assert!(!in_position, "Enter emitted while already in position");
                            in_position = true;
                        }
                        Intent::Exit { .. } => {
                            prop_assert!(in_position, "Exit emitted while flat");
                            in_position = false;
                        }
                        // Not emitted by the signal_based Interpreter under test here,
                        // or (CancelEntry) never with nothing working.
                        Intent::Buy { .. } | Intent::Halt { .. } | Intent::CancelEntry { .. } => {}
                    }
                }
                apply_intents(&mut positions, &intents, close);
            }
        }
    }

    proptest! {
        // #154 against a SLOW and LAGGING broker. Every entry rests unfilled
        // for an arbitrary number of bars (0 = fills before the next bar, as
        // every older test assumes; some rest past `MAX_ENTRY_REST_BARS`), and
        // once filled the position read may lag the fill by a bar. A cancel
        // takes effect before the next bar. Over a level-triggered signal and
        // arbitrary prices the interpreter must never enter while an entry of
        // its own is working, filled-but-not-yet-visible, or held; never exit
        // a position that is not visible; cancel only a working entry; and
        // never let one work more than `MAX_ENTRY_REST_BARS` bars.
        #[test]
        fn a_slow_fill_never_stacks_a_second_entry(
            steps in prop::collection::vec((1i64..=1000, 0u32..8, 0u32..2), 3..60),
        ) {
            let mut interp = Interpreter::new(&rsi_spec(), Side::Long).unwrap();
            let mut held = false;
            // Bars left before the working entry fills, and the lag it will
            // have once it does.
            let mut working_for: Option<(u32, u32)> = None;
            // When the working entry was submitted: the close of its bar.
            let mut submitted_ns = 0i64;
            // Bars left before a filled entry shows up as a position.
            let mut lagging_for: Option<u32> = None;
            let mut worked = 0i64;

            for (i, (close, delay, lag)) in steps.into_iter().enumerate() {
                if let Some((left, fill_lag)) = working_for {
                    if left == 0 {
                        working_for = None;
                        lagging_for = Some(fill_lag);
                    } else {
                        working_for = Some((left - 1, fill_lag));
                    }
                }
                if let Some(left) = lagging_for {
                    if left == 0 {
                        held = true;
                        lagging_for = None;
                    } else {
                        lagging_for = Some(left - 1);
                    }
                }
                if working_for.is_some() {
                    worked += 1;
                    prop_assert!(worked <= MAX_ENTRY_REST_BARS, "bar {}: entry worked {} bars", i, worked);
                } else {
                    worked = 0;
                }
                let positions = if held { pos(close) } else { Vec::new() };
                let open = if working_for.is_some() {
                    working_since("AAPL.US", OrderSide::Buy, submitted_ns)
                } else {
                    Vec::new()
                };
                let intents =
                    interp.on_bar("AAPL.US", &bar(close, i as i64 * DAY), &ctx_with(&positions, &open));

                for intent in &intents {
                    match intent {
                        Intent::Enter { .. } => {
                            prop_assert!(!held, "bar {}: entered while holding", i);
                            prop_assert!(working_for.is_none(), "bar {}: entered while an entry was working", i);
                            prop_assert!(lagging_for.is_none(), "bar {}: entered on a fill the positions read had not caught up with", i);
                            working_for = Some((delay, lag));
                            submitted_ns = (i as i64 + 1) * DAY;
                        }
                        Intent::CancelEntry { .. } => {
                            prop_assert!(working_for.is_some(), "bar {}: cancelled with nothing working", i);
                            working_for = None;
                        }
                        Intent::Exit { .. } => {
                            prop_assert!(held, "bar {}: exited a position that is not visible", i);
                            held = false;
                        }
                        Intent::Buy { .. } | Intent::Halt { .. } => {}
                    }
                }
            }
        }
    }

    proptest! {
        // Totality regression for the `NewsSentiment` i64-overflow hole
        // (FIX 1): a huge `lookback_hours` combined with extreme
        // `ctx.news.ts_ns` / `bar.ts_ns` used to overflow the raw i64
        // multiply/subtract in `NewsSentiment::update` and panic under
        // overflow-checks. This is exactly the case the plain
        // `on_bar_never_panics_and_respects_position_invariants` proptest
        // above didn't cover, since that one always runs with
        // `ctx.news = None` (the `sample_spec()` SmaCross spec never reads
        // it). Builds a `NewsSentiment`-signal spec (mirroring
        // `news_sentiment_spec()`) with an arbitrary `lookback_hours`, feeds
        // arbitrary `ctx.news` and `bar.ts_ns`, and asserts `on_bar` never
        // panics.
        #[test]
        fn on_bar_never_panics_with_arbitrary_news_sentiment_inputs(
            lookback_hours in any::<Option<u32>>(),
            news_score in any::<Decimal>(),
            news_ts_ns in any::<i64>(),
            bar_ts_ns in any::<i64>(),
        ) {
            let mut spec = news_sentiment_spec();
            if let SpecSignal::NewsSentiment { lookback_hours: lh, .. } = &mut spec.signals[0] {
                *lh = lookback_hours;
            }
            let mut interp = Interpreter::new(&spec, Side::Long).unwrap();
            let no_positions: Vec<Position> = Vec::new();
            let ctx = EvalCtx {
                positions: &no_positions,
                working_orders: Some(&[]),
                equity: Decimal::from(100_000),
                day_start_equity: Decimal::from(100_000),
                peak_equity: Decimal::from(100_000),
                news: Some(crate::NewsInput {
                    score: news_score,
                    ts_ns: news_ts_ns,
                }),
                funding: None,
            };
            let b = bar(100, bar_ts_ns);

            let _intents = interp.on_bar("AAPL.US", &b, &ctx); // must not panic
        }
    }
}
