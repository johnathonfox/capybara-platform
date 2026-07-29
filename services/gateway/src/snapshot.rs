//! Assemble the `snapshot` message from the LVC for a subscription: the latest
//! quote (or crypto mid) for each subscribed instrument, plus all orders and
//! positions for a filtered subset of instruments (see below).
//!
//! Orders are sent in full, unfiltered by who is asking, because the platform
//! is single-operator by design: they are account-level broker facts on one
//! broker account, not per-user rows (CLAUDE.md principle #9). That is an
//! invariant to uphold, not an oversight to fix — adding a second operator
//! means adding a sub-ledger reconciled against broker truth, and this
//! function would be one of the places that has to change.
//!
//! Positions are NOT sent unfiltered. `build()` below returns a position only
//! for an instrument in the union of the caller's subscribed instruments and
//! the instruments that have an order in this snapshot — a held position with
//! no open order and no quote subscription is silently omitted. This is a
//! known defect, not an invariant: it is tracked as finding I1 in
//! `docs/superpowers/specs/2026-07-28-sp3-order-path-ui-design.md` and is
//! slated for that spec's Branch 2.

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
            // Best-effort snapshot assembly: a read failure here just omits
            // the position from this one response (the client can resync
            // on the next snapshot), so the error/absent distinction that
            // the running-net update in `ingest::run_orders` needs does not
            // apply to this call site.
            if let Some(net) = lvc::get_position(conn, inst).await.ok().flatten() {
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
