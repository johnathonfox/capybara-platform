//! core-api library surface. Phase 2 introduces the OMS (sub-project B): the
//! authoritative order state machine that projects broker truth
//! (`broker.order_updates.v1`) into order state and emits `orders.OrderEvent`
//! on `oms.order_events.v1`. The pure core (`oms::status`, `oms::state`) is
//! separated from the I/O shell (`oms::db`, `oms::consume`) so it is exhaustively
//! unit-testable without a broker or a database.

pub mod account_pnl;
pub mod admin;
pub mod analyst;
pub mod auth;
pub mod banking;
pub mod briefs;
pub mod capabilities;
pub mod feeds;
pub mod followed;
pub mod ideas;
pub mod leaderboard;
pub mod market_session;
pub mod marketdata_feeds;
pub mod oms;
pub mod order_path;
pub mod passthrough;
pub mod reconcile;
pub mod risk;
pub mod risk_health;
pub mod scanner;
pub mod settings;
pub mod strategy_registry;
pub mod submit;
pub mod system;
pub mod watch;
