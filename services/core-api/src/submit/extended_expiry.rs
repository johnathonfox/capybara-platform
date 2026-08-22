//! Bounding how long a bot's extended-hours order may rest (R2).
//!
//! An extended-hours order has to be a `limit`, and Alpaca accepts only `day`
//! or `gtc` for it. **Neither time-in-force is bounded by the session.** A
//! `day` limit placed at 05:00 that does not fill is still resting when the
//! regular session opens at 09:30, where it can fill on a decision four and a
//! half hours old at a price the strategy never evaluated — the stale-decision
//! failure `F-8` already cost us once.
//!
//! Alpaca's documentation does not say what becomes of an unfilled pre-market
//! order at the open, and this account's order history holds no naturally
//! expired extended order to read the answer off. So the platform owns the
//! deadline rather than inheriting one it cannot verify: if the broker does
//! cancel at 09:30 this pass finds nothing and costs one list call, and if it
//! does not, this pass is the only thing between a stale decision and a fill.
//!
//! **Order-driven, not position-driven.** [`super::protect::sweep_unprotected`]
//! walks entries that filled; an entry that never filled has no position, so it
//! is invisible there. This walks the broker's live orders instead, which is the
//! only place an unfilled entry exists.
//!
//! The lifetime rules themselves are pure and live in
//! [`super::protect::plan::expired_extended_orders`]; this module is the shell
//! that fetches, filters by ownership, and cancels.

use sqlx::PgPool;
use tracing::{info, warn};

use super::protect::plan::{self, ExpiredExtended};
use super::protect::ProtectDeps;

/// What one expiry pass did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ExpiryStats {
    /// Live extended-hours limits found past a bound, before ownership.
    pub expired: usize,
    /// Of those, the ones a strategy placed and this may therefore cancel.
    pub ours: usize,
    pub canceled: usize,
    pub errors: usize,
}

/// Cancel every bot-placed extended-hours order whose lifetime has run out.
///
/// Takes [`ProtectDeps`] rather than minting a near-identical deps struct of
/// its own: it needs exactly that pool and that paced client, and the reconcile
/// tick already holds one.
///
/// Failures are counted and dropped, never propagated: this runs inside the
/// reconcile tick beside other independent repairs, and one uncancellable order
/// must not stop the rest of the pass. The next tick retries.
pub async fn expire_extended_orders(deps: &ProtectDeps) -> ExpiryStats {
    let mut stats = ExpiryStats::default();

    let live = match deps.client.list_open_orders().await {
        Ok(orders) => orders,
        Err(err) => {
            warn!(error = %err, "extended expiry: could not list live orders");
            metrics::counter!("extended_expiry_errors_total").increment(1);
            stats.errors += 1;
            return stats;
        }
    };

    let expired = plan::expired_extended_orders(
        &live,
        common::time::now_unix_ns(),
        plan::extended_exit_max_age_ns(),
    );
    stats.expired = expired.len();
    if expired.is_empty() {
        return stats;
    }

    let ours = match bot_placed(&deps.pool, &expired).await {
        Ok(ours) => ours,
        Err(err) => {
            // Fail CLOSED, which here means cancelling nothing. Without the
            // ownership answer every candidate is equally likely to be an
            // operator's own resting limit, and cancelling one of those is a
            // worse outcome than leaving a stale bot order for one more tick.
            warn!(error = %err, "extended expiry: ownership lookup failed; cancelling nothing");
            metrics::counter!("extended_expiry_errors_total").increment(1);
            stats.errors += 1;
            return stats;
        }
    };
    stats.ours = ours.len();

    for order in ours {
        match deps.client.cancel_order_by_id(&order.order_id).await {
            Ok(()) => {
                info!(
                    client_order_id = %order.client_order_id,
                    canceled_order_id = %order.order_id,
                    reason = ?order.reason,
                    "expired a bot's extended-hours order before it could fill on a stale decision"
                );
                metrics::counter!("extended_orders_expired_total").increment(1);
                stats.canceled += 1;
            }
            Err(err) => {
                warn!(
                    client_order_id = %order.client_order_id,
                    order_id = %order.order_id,
                    error = %err,
                    "could not expire an extended-hours order; it may still fill"
                );
                metrics::counter!("extended_expiry_errors_total").increment(1);
                stats.errors += 1;
            }
        }
    }
    stats
}

/// Narrow a candidate list to the orders a STRATEGY placed.
///
/// **Why ownership is checked at all.** A human operator may deliberately rest
/// an extended-hours limit for a whole session and would not thank us for
/// cancelling it — they set `extended_hours` by hand and meant it. A bot cannot
/// set that flag on the wire at all; core-api derives it in
/// `http::route_entry_to_extended_session`, and the resulting row carries the
/// strategy that asked. So `strategy_id IS NOT NULL` is exactly "a bot placed
/// this", and an order with no row here at all — placed outside this platform —
/// is likewise left alone.
async fn bot_placed(
    pool: &PgPool,
    candidates: &[ExpiredExtended],
) -> Result<Vec<ExpiredExtended>, sqlx::Error> {
    let keys: Vec<String> = candidates
        .iter()
        .map(|c| c.client_order_id.clone())
        .collect();
    let owned: Vec<String> = sqlx::query_scalar(
        "SELECT client_order_id FROM order_submissions \
         WHERE client_order_id = ANY($1) AND strategy_id IS NOT NULL",
    )
    .bind(&keys)
    .fetch_all(pool)
    .await?;
    Ok(candidates
        .iter()
        .filter(|c| owned.contains(&c.client_order_id))
        .cloned()
        .collect())
}
