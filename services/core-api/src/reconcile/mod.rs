//! Slice E — order reconciliation. Fetches broker REST truth and emits
//! `RECONCILE`-tagged `BrokerOrderUpdate` synthetics onto
//! `broker.order_updates.v1`; B's OMS projects + dedups them. Never writes
//! `oms_orders` directly (one interpreter).

pub mod activities;
pub mod beat;
pub mod config;
pub mod convert;
pub mod pending;
pub mod sweep;
