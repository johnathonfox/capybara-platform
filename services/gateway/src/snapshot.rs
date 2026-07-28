//! Assemble the `snapshot` message from the LVC for a subscription: the latest
//! quote (or crypto mid) for each subscribed instrument, plus all orders and
//! positions.
//!
//! Orders and positions are sent in full, unfiltered by who is asking, because
//! the platform is single-operator by design: they are account-level broker
//! facts on one broker account, not per-user rows (CLAUDE.md principle #9).
//! This is an invariant to uphold, not an oversight to fix — adding a second
//! operator means adding a sub-ledger reconciled against broker truth, and
//! this function would be one of the places that has to change.

use std::collections::HashSet;

use crate::events::{PositionUpdate, ServerMsg};
use crate::lvc::{self, Conn};

pub async fn build(conn: &mut Conn, instruments: &[String]) -> ServerMsg {
    let mut quotes = Vec::new();
    for inst in instruments {
        if let Some(q) = lvc::get_quote(conn, inst).await {
            quotes.push(q);
        } else if let Some(m) = lvc::get_cryptomid(conn, inst).await {
            quotes.push(m);
        }
    }

    let orders = lvc::get_orders(conn).await;

    // Positions for the union of subscribed instruments and instruments that
    // have any order (so a held position shows even if not subscribed-for-quote).
    let mut positions = Vec::new();
    let mut seen = HashSet::new();
    for inst in instruments
        .iter()
        .chain(orders.iter().map(|o| &o.instrument_id))
    {
        if seen.insert(inst.clone()) {
            if let Some(net) = lvc::get_position(conn, inst).await {
                positions.push(PositionUpdate {
                    instrument_id: inst.clone(),
                    net_qty: net,
                });
            }
        }
    }

    ServerMsg::Snapshot {
        quotes,
        orders,
        positions,
    }
}
