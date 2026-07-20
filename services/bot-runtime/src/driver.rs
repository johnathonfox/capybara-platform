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
use crate::sink::{intent_to_action, OrderAction, OrderSink};
use crate::spec_boot::SpecInputs;
use crate::state::PeakTracker;

/// One closed timeframe-bar's evaluation. A broker-truth read failure logs +
/// meters and skips this bar's evaluation entirely (no decision on
/// stale/absent truth) rather than trading blind. `all_symbols` is the
/// spec's full `Universe::Static` symbol set (known at boot,
/// one-spec-per-process) — used ONLY to expand a `Halt` into a per-symbol
/// close+cancel; the interpreter itself still evaluates one `symbol` per call.
#[allow(clippy::too_many_arguments)] // every parameter is an independent, already-minimal input (engine/client/sink/peak + 6 per-bar values); bundling them into a struct would just move the same 10 fields one level down for no clarity gain, and would ripple into every call site (run_consumer_loop + 3 tests) for no behavioral benefit.
pub async fn on_closed_bar<C: CoreApiClient, S: OrderSink>(
    engine: &mut StrategyEngine,
    client: &C,
    sink: &mut S,
    peak: &mut PeakTracker,
    symbol: &str,
    all_symbols: &[String],
    bar: &Bar,
    stop_loss_pct: Option<Decimal>,
    take_profit_pct: Option<Decimal>,
    halted: &mut bool,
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
                sink.submit(OrderAction::Exit { symbol: s.clone() }).await;
            }
            let action = intent_to_action(
                intent,
                bar.close,
                ctx.equity,
                stop_loss_pct,
                take_profit_pct,
            );
            sink.submit(action).await;
            *halted = true;
        } else {
            let action = intent_to_action(
                intent,
                bar.close,
                ctx.equity,
                stop_loss_pct,
                take_profit_pct,
            );
            sink.submit(action).await;
        }
    }
}

/// Consume `md.bars.1m.v1`, filter to the spec's universe, roll up to the
/// spec's timeframe, and call `on_closed_bar` for each completed bucket.
/// Mirrors `services/gateway/src/ingest.rs`'s loop shape: one bad frame
/// logs, counts, and the loop continues.
pub async fn run_consumer_loop<C: CoreApiClient, S: OrderSink>(
    brokers: &str,
    group: &str,
    inputs: SpecInputs,
    engine: &mut StrategyEngine,
    client: &C,
    sink: &mut S,
) -> anyhow::Result<()> {
    let consumer: bus::Consumer<contracts::proto::market::Bar> =
        bus::Consumer::subscribe(brokers, group)?;
    let mut roller = spec_engine::timeframe::Roller::new(inputs.timeframe);
    let mut peak = PeakTracker::new();
    let mut halted = false;

    loop {
        match consumer.recv().await {
            Ok(proto_bar) => {
                if !in_universe(&proto_bar.instrument_id, &inputs.symbols) {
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
                if let Some(closed) = roller.push(bar) {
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
                        &mut halted,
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
    use super::*;
    use crate::core_api_client::CoreApiError;
    use crate::sink::RecordingSink;
    use contracts::spec::{
        AnySpec, DataFeed, Entry, EntryRule, Evaluate, Exit as SpecExit, OrderType, Risk, Schedule,
        Signal as SpecSignal, Sizing, SpecAssetClass, StrategySpec, Timeframe, Universe,
        UniverseStatic,
    };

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
            volume: Decimal::ZERO,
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
            &mut halted,
        )
        .await;

        assert_eq!(
            sink.actions,
            vec![
                OrderAction::Exit {
                    symbol: "AAPL.US".to_string()
                },
                OrderAction::Exit {
                    symbol: "MSFT.US".to_string()
                },
                OrderAction::Halt {
                    reason: spec_engine::HaltReason::DailyLossKill
                },
            ]
        );
        assert!(halted);
    }
}
