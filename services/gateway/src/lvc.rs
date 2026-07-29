//! Redis last-value cache. Values are JSON; only the latest per key is kept.
//! Keys: lvc:quote:<inst>, lvc:cryptomid:<inst>, lvc:order:<id>, the set
//! lvc:orders, lvc:position:<inst>, the set lvc:positions. Money stays a
//! decimal string inside JSON.
//!
//! `lvc:positions` is the index that lets `snapshot::build` enumerate every
//! instrument this cache holds a position for. Without it a held position on
//! an instrument with no open order and no quote subscription was silently
//! omitted from the snapshot (spec finding I1) — the same role `lvc:orders`
//! already plays for orders.

use redis::aio::MultiplexedConnection;
use redis::AsyncCommands;

use crate::events::{OrderUpdate, QuoteUpdate};

pub type Conn = MultiplexedConnection;

pub const ORDERS_SET: &str = "lvc:orders";
pub const POSITIONS_SET: &str = "lvc:positions";

pub fn quote_key(inst: &str) -> String {
    format!("lvc:quote:{inst}")
}
pub fn cryptomid_key(inst: &str) -> String {
    format!("lvc:cryptomid:{inst}")
}
pub fn order_key(id: &str) -> String {
    format!("lvc:order:{id}")
}
pub fn position_key(inst: &str) -> String {
    format!("lvc:position:{inst}")
}

async fn set_json<T: serde::Serialize>(
    conn: &mut Conn,
    key: &str,
    val: &T,
) -> redis::RedisResult<()> {
    let s = serde_json::to_string(val).unwrap_or_default();
    conn.set::<_, _, ()>(key, s).await
}

async fn get_json<T: serde::de::DeserializeOwned>(conn: &mut Conn, key: &str) -> Option<T> {
    let s: Option<String> = conn.get(key).await.ok().flatten();
    s.and_then(|s| serde_json::from_str(&s).ok())
}

pub async fn set_quote(conn: &mut Conn, q: &QuoteUpdate) -> redis::RedisResult<()> {
    set_json(conn, &quote_key(&q.instrument_id), q).await
}
pub async fn get_quote(conn: &mut Conn, inst: &str) -> Option<QuoteUpdate> {
    get_json(conn, &quote_key(inst)).await
}
pub async fn set_cryptomid(conn: &mut Conn, q: &QuoteUpdate) -> redis::RedisResult<()> {
    set_json(conn, &cryptomid_key(&q.instrument_id), q).await
}
pub async fn get_cryptomid(conn: &mut Conn, inst: &str) -> Option<QuoteUpdate> {
    get_json(conn, &cryptomid_key(inst)).await
}
pub async fn set_order(conn: &mut Conn, o: &OrderUpdate) -> redis::RedisResult<()> {
    set_json(conn, &order_key(&o.order_id), o).await
}
pub async fn get_order(conn: &mut Conn, id: &str) -> Option<OrderUpdate> {
    get_json(conn, &order_key(id)).await
}
pub async fn add_order_id(conn: &mut Conn, id: &str) -> redis::RedisResult<()> {
    conn.sadd::<_, _, ()>(ORDERS_SET, id).await
}
pub async fn all_order_ids(conn: &mut Conn) -> Vec<String> {
    conn.smembers(ORDERS_SET).await.unwrap_or_default()
}

/// All order projections (for the snapshot). Best-effort: skips any that fail
/// to load/parse.
pub async fn get_orders(conn: &mut Conn) -> Vec<OrderUpdate> {
    let ids = all_order_ids(conn).await;
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(o) = get_order(conn, &id).await {
            out.push(o);
        }
    }
    out
}

/// Write the running net for an instrument and index the instrument in
/// [`POSITIONS_SET`] so `snapshot::build` can enumerate it. Both writes are
/// best-effort in the same sense as every other LVC write: the cache is
/// regenerable, and a missed `sadd` costs that instrument its unsolicited
/// snapshot row only until its next position update.
pub async fn set_position(conn: &mut Conn, inst: &str, net_qty: &str) -> redis::RedisResult<()> {
    conn.set::<_, _, ()>(position_key(inst), net_qty).await?;
    conn.sadd::<_, _, ()>(POSITIONS_SET, inst).await
}
/// Unlike the other `get_*` helpers, this one surfaces the raw `RedisResult`
/// instead of collapsing a genuine read failure into `None`. The position
/// math treats "Redis errored" and "nothing stored yet" as different facts
/// (see `positions::resolve_old_position`), so this boundary must keep them
/// distinguishable — `Ok(None)` is a legitimate absent key, `Err(_)` is not.
pub async fn get_position(conn: &mut Conn, inst: &str) -> redis::RedisResult<Option<String>> {
    conn.get(position_key(inst)).await
}

/// Every instrument this cache holds a position for. Empty (never an error)
/// if the set is missing — a gateway whose Redis was flushed simply has no
/// positions it knows about yet.
pub async fn all_position_instruments(conn: &mut Conn) -> Vec<String> {
    conn.smembers(POSITIONS_SET).await.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_builders() {
        assert_eq!(quote_key("AAPL.US"), "lvc:quote:AAPL.US");
        assert_eq!(order_key("o1"), "lvc:order:o1");
        assert_eq!(position_key("BTC-USD.X"), "lvc:position:BTC-USD.X");
    }
}
