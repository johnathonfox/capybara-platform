//! Assemble the `snapshot` message from the LVC for a subscription: the latest
//! quote (or crypto mid) for each subscribed instrument, plus all orders and
//! all positions.
//!
//! Orders and positions are both sent in full, unfiltered by who is asking,
//! because the platform is single-operator by design: they are account-level
//! broker facts on one broker account, not per-user rows (CLAUDE.md principle
//! #9). That is an invariant to uphold, not an oversight to fix — adding a
//! second operator means adding a sub-ledger reconciled against broker truth,
//! and this function would be one of the places that has to change.
//!
//! Positions used to be filtered to the union of the caller's subscribed
//! instruments and the instruments carrying an order, so a held position with
//! no open order and no quote subscription vanished from the snapshot. That
//! was spec finding I1 and it is fixed here: `lvc::all_position_instruments`
//! (the `lvc:positions` index) enumerates every position the cache holds, and
//! the subscribed instruments and order instruments are unioned on top so the
//! result is a strict superset of the old behavior even against a Redis that
//! predates the index.
//!
//! The position list is sorted by instrument id. `SMEMBERS` returns an
//! arbitrary order, and a snapshot whose row order changes between runs is
//! not something a golden fixture can pin.
//!
//! **`partial`.** A transient Redis failure used to make `get_orders`
//! collapse to an empty `Vec` with no signal beyond a server-side log/metric
//! — and the client's `fold` (Task 5, spec finding I2) now *replaces* its
//! order map on every snapshot, so an empty `orders` array looked identical
//! to a genuinely flat book and wiped live orders off the operator's screen
//! (final whole-branch review, IMPORTANT 1). `partial` on the outgoing
//! `ServerMsg::Snapshot` carries that distinction across the wire: true when
//! any underlying read (the `lvc:orders` index, an individual order, the
//! `lvc:positions` index, or an individual position) failed, so this
//! snapshot's `orders`/`positions` may be truncated. The client folds a
//! partial snapshot additively instead of replacing.

use std::collections::HashSet;

use crate::events::{PositionUpdate, ServerMsg};
use crate::lvc::{self, Conn};

pub async fn build(conn: &mut Conn, instruments: &[String]) -> ServerMsg {
    let mut quotes = Vec::new();
    for inst in instruments {
        // BOTH keys, merged — not one or the other. The cache stores
        // `md.quotes.v1` and `md.crypto_mid.v1` under separate keys, and each
        // holds only its own half of the row (bid/ask vs mid). This was an
        // `else if`, so a crypto instrument with both cached returned the
        // quote and silently dropped the mid: a reconnect rendered an em-dash
        // in the MID column for an instrument whose mid was sitting in Redis.
        let quote = lvc::get_quote(conn, inst).await;
        let mid = lvc::get_cryptomid(conn, inst).await;
        match (quote, mid) {
            (Some(q), Some(m)) => {
                // Later observation layered over the earlier one, so whichever
                // was cached most recently supplies `ts_ns`.
                let merged = if m.ts_ns >= q.ts_ns {
                    m.merged_over(&q)
                } else {
                    q.merged_over(&m)
                };
                quotes.push(merged);
            }
            (Some(q), None) => quotes.push(q),
            (None, Some(m)) => quotes.push(m),
            (None, None) => {}
        }
    }

    let (orders, orders_partial) = lvc::get_orders(conn).await;

    // Every instrument the cache holds a position for, unioned with the
    // caller's subscribed instruments and every instrument carrying an order.
    // The union keeps this a superset of the pre-index behavior: a Redis that
    // has positions written but no `lvc:positions` members yet still yields
    // exactly what it used to.
    //
    // A failed `SMEMBERS lvc:positions` is surfaced (log + metric) rather
    // than silently degraded to "no indexed positions" — falling all the way
    // back to empty here would still leave the union fallback (subscribed +
    // order instruments) intact, but a held position with neither an order
    // nor a subscription would then vanish exactly as it did before the
    // index existed, with no signal that anything went wrong.
    let mut positions_partial = false;
    let indexed = match lvc::all_position_instruments(conn).await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "lvc smembers lvc:positions failed while building snapshot; indexed positions may be incomplete"
            );
            metrics::counter!("gateway_position_read_failed_total").increment(1);
            positions_partial = true;
            Vec::new()
        }
    };
    let mut positions = Vec::new();
    let mut seen = HashSet::new();
    for inst in indexed
        .iter()
        .chain(instruments.iter())
        .chain(orders.iter().map(|o| &o.instrument_id))
    {
        if seen.insert(inst.clone()) {
            // A genuine Redis error here is surfaced (log + metric), not
            // swallowed into "no position" the way this call site used to
            // (`.ok().flatten()`) — a swallow here would show the operator a
            // short position list with no indication anything failed. An
            // absent key (`Ok(None)`) is still a legitimate "no position,"
            // same as everywhere else in this module.
            match lvc::get_position(conn, inst).await {
                Ok(Some(net)) => positions.push(PositionUpdate {
                    instrument_id: inst.clone(),
                    net_qty: net,
                }),
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(
                        instrument_id = %inst,
                        error = %e,
                        "lvc get_position failed while building snapshot; position omitted"
                    );
                    metrics::counter!("gateway_position_read_failed_total").increment(1);
                    positions_partial = true;
                }
            }
        }
    }
    positions.sort_by(|a, b| a.instrument_id.cmp(&b.instrument_id));

    ServerMsg::Snapshot {
        quotes,
        orders,
        positions,
        partial: orders_partial || positions_partial,
    }
}
