//! Batched, idempotent inserts. Each flush is one multi-row INSERT with
//! ON CONFLICT DO NOTHING, so replayed/at-least-once duplicates are absorbed.

use sqlx::{PgPool, Postgres, QueryBuilder};

use crate::rows::{BarRow, CryptoMidRow, QuoteRow, TradeRow};

pub async fn insert_trades(pool: &PgPool, rows: &[TradeRow]) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "INSERT INTO md_trades \
         (ts_event, instrument_id, source, ts_event_ns, ts_recv_ns, price, size, seq) ",
    );
    qb.push_values(rows, |mut b, r| {
        b.push_bind(r.ts_event)
            .push_bind(&r.instrument_id)
            .push_bind(r.source)
            .push_bind(r.ts_event_ns)
            .push_bind(r.ts_recv_ns)
            .push_bind(r.price)
            .push_bind(r.size)
            .push_bind(r.seq);
    });
    qb.push(" ON CONFLICT DO NOTHING");
    Ok(qb.build().execute(pool).await?.rows_affected())
}

pub async fn insert_quotes(pool: &PgPool, rows: &[QuoteRow]) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "INSERT INTO md_quotes \
         (ts_event, instrument_id, source, ts_event_ns, ts_recv_ns, bid_px, bid_sz, ask_px, ask_sz, seq) ",
    );
    qb.push_values(rows, |mut b, r| {
        b.push_bind(r.ts_event)
            .push_bind(&r.instrument_id)
            .push_bind(r.source)
            .push_bind(r.ts_event_ns)
            .push_bind(r.ts_recv_ns)
            .push_bind(r.bid_px)
            .push_bind(r.bid_sz)
            .push_bind(r.ask_px)
            .push_bind(r.ask_sz)
            .push_bind(r.seq);
    });
    qb.push(" ON CONFLICT DO NOTHING");
    Ok(qb.build().execute(pool).await?.rows_affected())
}

// Bars are immutable per (ts_open, instrument_id, span, source) — published once
// at minute-close — so ON CONFLICT DO NOTHING keeps the first write; if the
// aggregator ever emits corrected/late bars, this would silently keep the
// stale one and must be revisited.
pub async fn insert_bars(pool: &PgPool, rows: &[BarRow]) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "INSERT INTO md_bars_1m \
         (ts_open, instrument_id, span, source, ts_open_ns, open, high, low, close, volume, trade_count) ",
    );
    qb.push_values(rows, |mut b, r| {
        b.push_bind(r.ts_open)
            .push_bind(&r.instrument_id)
            .push_bind(&r.span)
            .push_bind(r.source)
            .push_bind(r.ts_open_ns)
            .push_bind(r.open)
            .push_bind(r.high)
            .push_bind(r.low)
            .push_bind(r.close)
            .push_bind(r.volume)
            .push_bind(r.trade_count);
    });
    qb.push(" ON CONFLICT DO NOTHING");
    Ok(qb.build().execute(pool).await?.rows_affected())
}

pub async fn insert_crypto_mid(pool: &PgPool, rows: &[CryptoMidRow]) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "INSERT INTO md_crypto_mid \
         (ts, instrument_id, ts_ns, mid, venue_deviation_bps, venue_count) ",
    );
    qb.push_values(rows, |mut b, r| {
        b.push_bind(r.ts)
            .push_bind(&r.instrument_id)
            .push_bind(r.ts_ns)
            .push_bind(r.mid)
            .push_bind(r.venue_deviation_bps)
            .push_bind(r.venue_count);
    });
    qb.push(" ON CONFLICT DO NOTHING");
    Ok(qb.build().execute(pool).await?.rows_affected())
}
