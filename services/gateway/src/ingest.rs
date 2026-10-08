//! Three bus consumer loops. Each writes the Redis LVC (snapshot source) and
//! broadcasts a typed delta (in-process fan-out). Group `gateway`, auto-commit
//! (the LVC is a regenerable cache). A decode/Redis error logs+counts and the
//! loop continues — one bad frame never kills ingest.

use tokio::sync::broadcast;

use bus::Consumer;
use contracts::proto::market::{CryptoMid, Quote, Source};
use contracts::proto::orders::OrderEvent;

use crate::events::{self, PositionUpdate, ServerMsg};
use crate::lvc::{self, Conn};
use crate::positions;

pub type Broadcast = broadcast::Sender<ServerMsg>;

const GROUP: &str = "gateway";

/// Whether a venue quote may stand as an instrument's touch — in the cache
/// core-api's freshness and marketability gates read, and on screen.
///
/// Binance may not (#109). Its book is quoted in USDT, not the USD the
/// instrument is priced in (only the crypto-mid folds it, with a rate), and
/// its frames carry no vendor clock, so every one is stamped with receive time
/// and would always look like the freshest quote a venue has.
pub fn is_usd_touch(q: &Quote) -> bool {
    q.source != Source::Binance as i32
}

pub async fn run_quotes(brokers: String, mut conn: Conn, tx: Broadcast) -> anyhow::Result<()> {
    let consumer: Consumer<Quote> = Consumer::subscribe(&brokers, GROUP)?;
    loop {
        match consumer.recv().await {
            Ok(q) if !is_usd_touch(&q) => {
                metrics::counter!("gateway_quotes_not_a_usd_touch_total").increment(1);
            }
            Ok(q) => {
                let u = events::quote_from_proto(&q);
                // An older quote than the one held is not shown either, or a
                // screen would flick back to it until the next tick.
                let newest = match lvc::set_quote(&mut conn, &u).await {
                    Ok(written) => written,
                    Err(e) => {
                        tracing::warn!(error = %e, "lvc set_quote");
                        metrics::counter!("gateway_lvc_errors_total").increment(1);
                        true
                    }
                };
                if newest {
                    let _ = tx.send(ServerMsg::Quote(u));
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "quote decode/recv");
                metrics::counter!("gateway_decode_errors_total").increment(1);
            }
        }
    }
}

pub async fn run_cryptomid(brokers: String, mut conn: Conn, tx: Broadcast) -> anyhow::Result<()> {
    let consumer: Consumer<CryptoMid> = Consumer::subscribe(&brokers, GROUP)?;
    loop {
        match consumer.recv().await {
            Ok(cm) => {
                let u = events::mid_from_proto(&cm);
                if let Err(e) = lvc::set_cryptomid(&mut conn, &u).await {
                    tracing::warn!(error = %e, "lvc set_cryptomid");
                    metrics::counter!("gateway_lvc_errors_total").increment(1);
                }
                let _ = tx.send(ServerMsg::Quote(u));
            }
            Err(e) => {
                tracing::warn!(error = %e, "cryptomid decode/recv");
                metrics::counter!("gateway_decode_errors_total").increment(1);
            }
        }
    }
}

pub async fn run_orders(brokers: String, mut conn: Conn, tx: Broadcast) -> anyhow::Result<()> {
    let consumer: Consumer<OrderEvent> = Consumer::subscribe(&brokers, GROUP)?;
    loop {
        match consumer.recv().await {
            Ok(e) => {
                let u = events::order_from_proto(&e);
                // Position delta: prior order (if any) vs the new cumulative fill.
                // `get_order` now surfaces a genuine Redis error instead of
                // collapsing it into "no prior order" (finding I3) — treating
                // a failed read as "no prior order" would assume zero
                // contribution to remove and double-count the new fill, the
                // same class of silent-guess bug the position-base handling
                // below already refuses to make.
                let prior_read = lvc::get_order(&mut conn, &u.order_id).await;
                // The base the new net is computed from. `Err` (a genuine
                // Redis read failure) and an unparseable stored value both
                // resolve to `None` via `resolve_old_position` — same
                // refusal as an unrecognized side below, on the other
                // operand. A transient Redis blip used to collapse straight
                // to `Decimal::ZERO` here, so one bad read would overwrite a
                // correct stored net with a new net computed from an empty
                // base. `Ok(None)` (nothing stored yet) is the one case that
                // legitimately means zero and must keep working that way.
                let old_pos_read = lvc::get_position(&mut conn, &u.instrument_id).await;
                let old_pos_base = positions::resolve_old_position(match &old_pos_read {
                    Ok(Some(s)) => positions::PositionRead::Stored(s),
                    Ok(None) => positions::PositionRead::Absent,
                    Err(_) => positions::PositionRead::ReadFailed,
                });
                // A failed prior-order read folds into the same refusal as a
                // failed position-base read: both operands of the delta must
                // be known before we trust the result.
                let old_pos_base = if prior_read.is_err() {
                    None
                } else {
                    old_pos_base
                };
                let prior = prior_read.as_ref().ok().and_then(|p| p.clone());
                // `None` = a side this build does not understand, on this
                // event or on the stored prior one. Leave the net alone and
                // say so — writing a guess (the pre-I7 behavior wrote a
                // silent zero contribution) is how an operator ends up
                // trusting a position number that never moved.
                let next_pos = old_pos_base.and_then(|old_pos| {
                    positions::position_after(
                        old_pos,
                        prior
                            .as_ref()
                            .map(|p| (p.side.as_str(), p.filled_qty.as_str())),
                        &u.side,
                        &u.filled_qty,
                    )
                });

                if let Err(e) = lvc::set_order(&mut conn, &u).await {
                    tracing::warn!(error = %e, "lvc set_order");
                    metrics::counter!("gateway_lvc_errors_total").increment(1);
                }
                if let Err(e) = lvc::add_order_id(&mut conn, &u.order_id).await {
                    tracing::warn!(
                        order_id = %u.order_id,
                        error = %e,
                        "lvc add_order_id (lvc:orders index) failed; order may be unreachable via snapshot"
                    );
                    metrics::counter!("gateway_lvc_errors_total").increment(1);
                }
                let inst = u.instrument_id.clone();
                let order_id = u.order_id.clone();
                let side = u.side.clone();
                let _ = tx.send(ServerMsg::Order(u));

                match (old_pos_base, next_pos) {
                    (None, _) => {
                        // Base unknowable: skip the position update entirely.
                        // No compute-from-zero, no write, stored value
                        // untouched.
                        match (&prior_read, &old_pos_read) {
                            (Err(e), _) => tracing::warn!(
                                order_id = %order_id,
                                instrument_id = %inst,
                                error = %e,
                                "lvc get_order (prior) failed; net position left unchanged"
                            ),
                            (Ok(_), Err(e)) => tracing::warn!(
                                order_id = %order_id,
                                instrument_id = %inst,
                                error = %e,
                                "lvc get_position failed; net position left unchanged"
                            ),
                            (Ok(_), Ok(_)) => tracing::warn!(
                                order_id = %order_id,
                                instrument_id = %inst,
                                "stored position value unparseable; net position left unchanged"
                            ),
                        }
                        metrics::counter!("gateway_position_read_failed_total").increment(1);
                    }
                    (Some(old_pos), Some(new_pos)) if new_pos != old_pos => {
                        let net = new_pos.to_string();
                        // A net that resolves to exactly zero is not stored —
                        // it is removed from the cache and its index entry
                        // instead, so a flat position does not linger in
                        // every future snapshot forever (spec finding
                        // I-flat-positions). Compared as `Decimal`
                        // (`new_pos`), never as the rendered string, so
                        // "0.00" counts the same as "0".
                        let write = if new_pos.is_zero() {
                            lvc::clear_position(&mut conn, &inst).await
                        } else {
                            lvc::set_position(&mut conn, &inst, &net).await
                        };
                        if let Err(e) = write {
                            tracing::warn!(
                                order_id = %order_id,
                                instrument_id = %inst,
                                error = %e,
                                "lvc position write failed; cache may be stale for this instrument"
                            );
                            metrics::counter!("gateway_lvc_errors_total").increment(1);
                        }
                        let _ = tx.send(ServerMsg::Position(PositionUpdate {
                            instrument_id: inst,
                            net_qty: net,
                        }));
                    }
                    // Recognized side, no net change (a replayed event, or a
                    // status transition with no new fill). Nothing to do.
                    (Some(_), Some(_)) => {}
                    (Some(_), None) => {
                        tracing::warn!(
                            order_id = %order_id,
                            instrument_id = %inst,
                            side = %side,
                            "unrecognized order side; net position left unchanged"
                        );
                        metrics::counter!("gateway_unknown_side_total").increment(1);
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "order decode/recv");
                metrics::counter!("gateway_decode_errors_total").increment(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_binance_quote_is_never_a_usd_touch() {
        let quote = |source: Source| Quote {
            instrument_id: "BTC-USD.X".into(),
            source: source as i32,
            ..Default::default()
        };
        assert!(!is_usd_touch(&quote(Source::Binance)));
        assert!(is_usd_touch(&quote(Source::Coinbase)));
        assert!(is_usd_touch(&quote(Source::Kraken)));
    }

    /// The feed report's list (`contracts::feeds`) is exactly this rule.
    #[test]
    fn the_feed_reports_non_usd_venues_are_this_rule() {
        assert_eq!(contracts::feeds::NON_USD_TOUCH_VENUES, &["binance"]);
    }
}
