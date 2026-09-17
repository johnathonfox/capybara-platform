//! Redis last-value cache. Values are JSON; only the latest per key is kept
//! (for `lvc:quote`, the latest by `ts_ns`, not by arrival — see `set_quote`).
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

/// Like [`get_json`], but surfaces a genuine Redis error instead of
/// collapsing it into "absent." `get_json` is fine for quotes — a dropped
/// quote read is resent on the next tick — but the order path is the more
/// dangerous list to under-report (a stale "no open orders" looks
/// identical to a genuinely flat book), so [`get_order`] uses this instead.
///
/// A value that *is* present but fails to parse as JSON is also an `Err`,
/// not an `Ok(None)`. Collapsing a corrupt entry to `Ok(None)` would make it
/// indistinguishable from a genuinely-absent key; every existing caller of
/// [`get_order`] already treats `Err` as "unknown, refuse and surface" (see
/// `ingest::run_orders`, `get_orders` below), so folding the parse failure
/// into the same `redis::RedisResult` — instead of adding a new error type —
/// gets the corrupt-vs-missing distinction for free at every call site.
async fn get_json_result<T: serde::de::DeserializeOwned>(
    conn: &mut Conn,
    key: &str,
) -> redis::RedisResult<Option<T>> {
    let s: Option<String> = conn.get(key).await?;
    match s {
        None => Ok(None),
        Some(s) => serde_json::from_str(&s).map(Some).map_err(|e| {
            redis::RedisError::from((
                redis::ErrorKind::TypeError,
                "lvc: corrupt JSON entry",
                e.to_string(),
            ))
        }),
    }
}

/// Newer-wins write of `lvc:quote:<inst>`, atomically in Redis.
///
/// Every crypto venue writes the same key, and a venue can deliver an OLDER
/// observation after another venue's newer one — Kraken's ticker only moves on
/// a trade. A plain `SET` let whichever venue wrote last win, so an older quote
/// could replace a newer one under core-api's freshness gate (#109). Equal
/// timestamps still replace.
///
/// The comparison is on the decimal digits of `ts_ns`, never a Lua number:
/// epoch nanoseconds are past 2^53, where a double drops the last digits.
/// Both sides are non-negative integers, so "longer, or same length and
/// lexically greater" is numeric order. A stored value with no `ts_ns` is
/// replaced.
const SET_IF_NOT_OLDER: &str = r#"
local held = redis.call('GET', KEYS[1])
if held then
  local held_ts = string.match(held, '"ts_ns":(%d+)')
  local incoming = ARGV[2]
  if held_ts and (#held_ts > #incoming or (#held_ts == #incoming and held_ts > incoming)) then
    return 0
  end
end
redis.call('SET', KEYS[1], ARGV[1])
return 1
"#;

/// `Ok(false)` when the held quote is newer and the incoming one was dropped.
pub async fn set_quote(conn: &mut Conn, q: &QuoteUpdate) -> redis::RedisResult<bool> {
    if q.ts_ns < 0 {
        // Cannot be ordered against the digits-only comparison above, and no
        // real observation has one. Keep whatever is held.
        return Ok(false);
    }
    let written: i64 = redis::Script::new(SET_IF_NOT_OLDER)
        .key(quote_key(&q.instrument_id))
        .arg(serde_json::to_string(q).unwrap_or_default())
        .arg(q.ts_ns.to_string())
        .invoke_async(conn)
        .await?;
    if written == 0 {
        metrics::counter!("gateway_lvc_quote_older_skipped_total").increment(1);
    }
    Ok(written == 1)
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
/// Unlike `get_quote`/`get_cryptomid`, this surfaces a genuine Redis error
/// rather than collapsing it into "no such order" — mirrors
/// [`get_position`]'s contract for the same reason: `Ok(None)` is a
/// legitimate absent key, `Err(_)` is not, and a caller computing a net
/// position from a missing "prior order" must be able to tell those apart
/// (see `ingest::run_orders`).
pub async fn get_order(conn: &mut Conn, id: &str) -> redis::RedisResult<Option<OrderUpdate>> {
    get_json_result(conn, &order_key(id)).await
}
pub async fn add_order_id(conn: &mut Conn, id: &str) -> redis::RedisResult<()> {
    conn.sadd::<_, _, ()>(ORDERS_SET, id).await
}
/// Every order id this cache is tracking. A failed `SMEMBERS` is surfaced
/// rather than degraded to empty — see [`get_orders`].
pub async fn all_order_ids(conn: &mut Conn) -> redis::RedisResult<Vec<String>> {
    conn.smembers(ORDERS_SET).await
}

/// All order projections (for the snapshot), plus whether the read was
/// partial. A genuine Redis error — on the `lvc:orders` index read or on an
/// individual order read — is logged and metered here instead of silently
/// collapsing into a shorter (or empty) list, the same posture
/// `snapshot::build` takes for positions. The returned list can still be
/// shorter than the true order book when Redis is unhealthy; what changes is
/// that the shortfall is now visible server-side (log + metric) *and*
/// signaled to the caller via the returned `bool`, so `snapshot::build` can
/// mark the outgoing `ServerMsg::Snapshot` `partial` rather than let a
/// client-side merge silently treat a truncated read as "no open orders"
/// (final whole-branch review, IMPORTANT 1).
pub async fn get_orders(conn: &mut Conn) -> (Vec<OrderUpdate>, bool) {
    let ids = match all_order_ids(conn).await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "lvc smembers lvc:orders failed; order list may be incomplete"
            );
            metrics::counter!("gateway_order_read_failed_total").increment(1);
            return (Vec::new(), true);
        }
    };
    let mut out = Vec::with_capacity(ids.len());
    let mut partial = false;
    for id in ids {
        match get_order(conn, &id).await {
            Ok(Some(o)) => out.push(o),
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(
                    order_id = %id,
                    error = %e,
                    "lvc get_order failed while building order list; order omitted"
                );
                metrics::counter!("gateway_order_read_failed_total").increment(1);
                partial = true;
            }
        }
    }
    (out, partial)
}

/// Write the running net for an instrument and index the instrument in
/// [`POSITIONS_SET`] so `snapshot::build` can enumerate it. The returned
/// `RedisResult` covers both writes (`?` propagates a failed `SET`; the
/// `SADD` result is returned directly) — the caller must handle it rather
/// than discard it, or a failed index write leaves that instrument
/// permanently unreachable by the union fallback in `snapshot::build`.
pub async fn set_position(conn: &mut Conn, inst: &str, net_qty: &str) -> redis::RedisResult<()> {
    conn.set::<_, _, ()>(position_key(inst), net_qty).await?;
    conn.sadd::<_, _, ()>(POSITIONS_SET, inst).await
}

/// Remove a flat (net-zero) position from the cache: delete its stored key
/// and drop it from the [`POSITIONS_SET`] index. Zero positions are not
/// stored — an instrument with no net exposure has nothing to show in a
/// snapshot, and storing "0" forever would leave every instrument ever
/// traded as a permanent row in every future snapshot. The caller decides
/// "zero" by comparing the net as a `Decimal` (never as a string, so
/// "0.00" counts) before calling this instead of [`set_position`].
pub async fn clear_position(conn: &mut Conn, inst: &str) -> redis::RedisResult<()> {
    conn.del::<_, ()>(position_key(inst)).await?;
    conn.srem::<_, _, ()>(POSITIONS_SET, inst).await
}

/// Unlike the other `get_*` helpers, this one surfaces the raw `RedisResult`
/// instead of collapsing a genuine read failure into `None`. The position
/// math treats "Redis errored" and "nothing stored yet" as different facts
/// (see `positions::resolve_old_position`), so this boundary must keep them
/// distinguishable — `Ok(None)` is a legitimate absent key, `Err(_)` is not.
pub async fn get_position(conn: &mut Conn, inst: &str) -> redis::RedisResult<Option<String>> {
    conn.get(position_key(inst)).await
}

/// Every instrument this cache holds a position for. A missing set (Redis
/// flushed, nothing written yet) is a legitimate empty list, but a failed
/// `SMEMBERS` is a genuine Redis error and must be surfaced the same way
/// [`all_order_ids`] does — collapsing it to empty is how "Redis is down"
/// becomes indistinguishable from "no positions."
pub async fn all_position_instruments(conn: &mut Conn) -> redis::RedisResult<Vec<String>> {
    conn.smembers(POSITIONS_SET).await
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
