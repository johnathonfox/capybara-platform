//! The strategy registry (Slice M): `strategies` + `strategy_promotions`.
//! Named `strategy_registry`/`StrategyRegistry` to avoid colliding with
//! `contracts::registry::Registry` (the instrument registry).

pub mod backtest_gate;
pub mod db;
pub mod factory_runs;
pub mod gate;
pub mod guard;
pub mod handover;
pub mod heartbeat;
pub mod http;
pub mod pnl;
pub mod risk_state;

pub use http::{router, StrategyRegistryState};
