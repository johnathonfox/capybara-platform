//! The strategy registry (Slice M): `strategies` + `strategy_promotions`.
//! Named `strategy_registry`/`StrategyRegistry` to avoid colliding with
//! `contracts::registry::Registry` (the instrument registry). `http.rs` and
//! its `pub use` land in Task 7.

pub mod db;
