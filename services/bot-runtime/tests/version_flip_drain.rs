//! #107: a stopping bot must not exit through an in-flight order unit, and
//! must not start a new one.
//!
//! Its own test binary on purpose: it marks the PROCESS-WIDE drain as stopping
//! and holds a process-wide critical section, which no other test in a shared
//! binary should see.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bot_runtime::core_api_client::{CoreApiClient, CoreApiError, EquitySnapshot};
use bot_runtime::driver::{on_closed_bar, FirstBarReport};
use bot_runtime::registry_client::{RegistryClient, RiskState};
use bot_runtime::sink::{Protection, RecordingSink};
use bot_runtime::state::PeakTracker;
use common::shutdown::DrainOutcome;
use contracts::spec::{
    AnySpec, DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule, Signal, Sizing,
    SpecAssetClass, StrategySpec, Timeframe, Universe, UniverseStatic,
};
use rust_decimal::Decimal;
use spec_engine::{Bar, StrategyEngine};

/// Counts every call, and reports equity 60% below yesterday's so that any bar
/// that DOES get evaluated trips the daily-loss kill and submits exits.
#[derive(Default)]
struct CountingClient {
    calls: AtomicUsize,
}

impl CoreApiClient for CountingClient {
    async fn get_working_orders(
        &self,
        _strategy_id: &str,
    ) -> Result<Vec<bot_runtime::core_api_client::OwnWorkingOrder>, CoreApiError> {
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn close_position(&self, _: &str, _cancel_resting: bool) -> Result<(), CoreApiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn cancel_orders(&self, _: &str) -> Result<(), CoreApiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    async fn get_positions(&self) -> Result<Vec<spec_engine::Position>, CoreApiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }
    async fn get_equity(&self) -> Result<EquitySnapshot, CoreApiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(EquitySnapshot {
            equity: Decimal::from(40_000),
            last_equity: Decimal::from(100_000),
        })
    }
}

fn spec() -> StrategySpec {
    StrategySpec {
        spec_version: "0.1".to_string(),
        id: "stopping".to_string(),
        name: None,
        notes: None,
        universe: Universe::Static(UniverseStatic {
            asset_class: SpecAssetClass::UsEquity,
            symbols: vec!["AAPL.US".to_string()],
        }),
        data: vec![DataFeed::Bars1m],
        signals: vec![Signal::SmaCross {
            id: "fs".to_string(),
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

/// A bar that closes while the process is draining (SIGTERM or a version
/// flip) must not start a new order unit on the version that is going away:
/// no core-api read, no decision, nothing submitted.
#[tokio::test]
async fn a_bar_that_closes_while_stopping_starts_no_new_order_unit() {
    common::shutdown::begin();
    let mut engine = StrategyEngine::from_any(&AnySpec::V1(spec())).unwrap();
    let client = CountingClient::default();
    let mut sink = RecordingSink::default();
    let mut peak = PeakTracker::new();
    let mut halted = false;
    let d = Decimal::from(100);
    let bar = Bar {
        open: d,
        high: d,
        low: d,
        close: d,
        volume: Decimal::ONE,
        ts_ns: 0,
    };

    on_closed_bar(
        &mut engine,
        &client,
        &mut sink,
        &mut peak,
        "AAPL.US",
        &["AAPL.US".to_string()],
        &bar,
        Some(Decimal::from(5)),
        None,
        Protection::Attached,
        1_786_973_460_000_000_000,
        &mut halted,
        None::<(&mut FirstBarReport, &Flipped)>,
    )
    .await;

    assert_eq!(
        sink.actions,
        vec![],
        "nothing may be submitted while stopping"
    );
    assert_eq!(client.calls.load(Ordering::SeqCst), 0);
    assert!(!halted);
}

/// A registry whose pointer has already moved off the booted version.
struct Flipped;

impl RegistryClient for Flipped {
    async fn active_version(&self, _id: &str) -> Result<Option<i32>, CoreApiError> {
        Ok(Some(2))
    }
    async fn spec_at(&self, _id: &str, _v: i32) -> Result<Option<String>, CoreApiError> {
        Ok(None)
    }
    async fn report_running_version(
        &self,
        _id: &str,
        _version: i32,
        _ts_ns: i64,
        _marks: &[(String, Decimal, Decimal)],
    ) -> Result<(), CoreApiError> {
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
    async fn risk_state(&self, _id: &str, _version: i32) -> Result<RiskState, CoreApiError> {
        Ok(RiskState {
            peak_equity: None,
            halted: false,
        })
    }
    async fn record_peak(
        &self,
        _id: &str,
        _version: i32,
        _peak: Decimal,
    ) -> Result<(), CoreApiError> {
        Ok(())
    }
    async fn record_halt(
        &self,
        _id: &str,
        _version: i32,
        _ts_ns: i64,
        _reason: &str,
    ) -> Result<(), CoreApiError> {
        Ok(())
    }
}

/// Real time, not `start_paused`: a paused clock auto-advances through the
/// drain's own deadline the moment the runtime idles, which would report a
/// timeout instead of the wait under test.
#[tokio::test]
async fn a_version_flip_waits_for_the_order_unit_in_flight() {
    // What `HttpOrderSink::submit` holds across cancel-then-close.
    let exit_in_flight = common::shutdown::critical().await;

    let watcher = tokio::spawn(async {
        bot_runtime::active_watch::watch_then_stop(&Flipped, "s", Some(1), 1).await
    });

    // The first poll lands at ~1s and sees the flip.
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert!(
        !watcher.is_finished(),
        "the watcher returned -- and main exits -- while an Exit was between \
         cancelling the stop and closing the position"
    );
    assert!(common::shutdown::is_stopping());

    drop(exit_in_flight);
    let outcome = tokio::time::timeout(Duration::from_secs(5), watcher)
        .await
        .expect("returns once the unit finishes")
        .unwrap();
    assert_eq!(outcome, DrainOutcome::Drained);
}
