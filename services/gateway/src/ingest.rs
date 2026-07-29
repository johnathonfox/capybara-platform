//! Three bus consumer loops. Each writes the Redis LVC (snapshot source) and
//! broadcasts a typed delta (in-process fan-out). Group `gateway`, auto-commit
//! (the LVC is a regenerable cache). A decode/Redis error logs+counts and the
//! loop continues — one bad frame never kills ingest.

use tokio::sync::broadcast;

use bus::Consumer;
use contracts::proto::market::{CryptoMid, Quote};
use contracts::proto::orders::OrderEvent;

use crate::events::{self, PositionUpdate, ServerMsg};
use crate::lvc::{self, Conn};
use crate::positions;

pub type Broadcast = broadcast::Sender<ServerMsg>;

const GROUP: &str = "gateway";

pub async fn run_quotes(brokers: String, mut conn: Conn, tx: Broadcast) -> anyhow::Result<()> {
    let consumer: Consumer<Quote> = Consumer::subscribe(&brokers, GROUP)?;
    loop {
        match consumer.recv().await {
            Ok(q) => {
                let u = events::quote_from_proto(&q);
                if let Err(e) = lvc::set_quote(&mut conn, &u).await {
                    tracing::warn!(error = %e, "lvc set_quote");
                    metrics::counter!("gateway_lvc_errors_total").increment(1);
                }
                let _ = tx.send(ServerMsg::Quote(u));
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
                let prior = lvc::get_order(&mut conn, &u.order_id).await;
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
                let _ = lvc::add_order_id(&mut conn, &u.order_id).await;
                let inst = u.instrument_id.clone();
                let order_id = u.order_id.clone();
                let side = u.side.clone();
                let _ = tx.send(ServerMsg::Order(u));

                match (old_pos_base, next_pos) {
                    (None, _) => {
                        // Base unknowable: skip the position update entirely.
                        // No compute-from-zero, no write, stored value
                        // untouched.
                        match &old_pos_read {
                            Err(e) => tracing::warn!(
                                order_id = %order_id,
                                instrument_id = %inst,
                                error = %e,
                                "lvc get_position failed; net position left unchanged"
                            ),
                            Ok(_) => tracing::warn!(
                                order_id = %order_id,
                                instrument_id = %inst,
                                "stored position value unparseable; net position left unchanged"
                            ),
                        }
                        metrics::counter!("gateway_position_read_failed_total").increment(1);
                    }
                    (Some(old_pos), Some(new_pos)) if new_pos != old_pos => {
                        let net = new_pos.to_string();
                        let _ = lvc::set_position(&mut conn, &inst, &net).await;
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
