//! Batched, idempotent inserts. Each flush is one multi-row INSERT with
//! ON CONFLICT DO NOTHING, so replayed/at-least-once duplicates are absorbed.

use sqlx::{PgPool, Postgres, QueryBuilder};

use crate::rows::{BarRow, CryptoMidRow, QuoteRow, TradeCorrectionRow, TradeRow};

pub async fn insert_trades(pool: &PgPool, rows: &[TradeRow]) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "INSERT INTO md_trades \
         (ts_event, instrument_id, source, ts_event_ns, ts_recv_ns, price, size, seq, exchange, \
          conditions, tape, bar_price, bar_volume) ",
    );
    qb.push_values(rows, |mut b, r| {
        b.push_bind(r.ts_event)
            .push_bind(&r.instrument_id)
            .push_bind(r.source)
            .push_bind(r.ts_event_ns)
            .push_bind(r.ts_recv_ns)
            .push_bind(r.price)
            .push_bind(r.size)
            .push_bind(r.seq)
            .push_bind(&r.exchange)
            .push_bind(&r.conditions)
            .push_bind(&r.tape)
            .push_bind(r.bar_price)
            .push_bind(r.bar_volume);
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

// Bars are published once per (ts_open, instrument_id, span, source) at
// minute-close — the aggregator refuses a late or replayed trade (#88) — so ON
// CONFLICT DO NOTHING keeps the first write. The one sanctioned rewrite of a
// stored bar is a vendor trade correction, applied after the insert by
// `corrections::apply_window` (#113).
pub async fn insert_bars(pool: &PgPool, rows: &[BarRow]) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "INSERT INTO md_bars_1m \
         (ts_open, instrument_id, span, source, ts_open_ns, open, high, low, close, volume, trade_count, \
          emitted_trade_count) ",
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
            .push_bind(r.trade_count)
            // What was folded at emission: the fixed target a correction
            // compares md_trades against before rebuilding (migration 0004).
            .push_bind(r.trade_count);
    });
    qb.push(" ON CONFLICT DO NOTHING");
    Ok(qb.build().execute(pool).await?.rows_affected())
}

/// Store trade corrections. A second correction of the SAME original print
/// replaces the first only when it was received later, so an at-least-once
/// redelivery of an old message cannot roll a newer one back.
pub async fn insert_trade_corrections(
    pool: &PgPool,
    rows: &[TradeCorrectionRow],
) -> Result<u64, sqlx::Error> {
    // Postgres refuses an ON CONFLICT DO UPDATE that touches one row twice in
    // a statement, and a batch can hold a redelivered duplicate: keep the
    // latest-received row per key.
    let same_key = |a: &TradeCorrectionRow, b: &TradeCorrectionRow| {
        a.ts_event == b.ts_event
            && a.instrument_id == b.instrument_id
            && a.source == b.source
            && a.exchange == b.exchange
            && a.orig_seq == b.orig_seq
    };
    let mut latest: Vec<&TradeCorrectionRow> = Vec::with_capacity(rows.len());
    for row in rows {
        match latest.iter_mut().find(|kept| same_key(kept, row)) {
            Some(kept) if kept.ts_recv_ns < row.ts_recv_ns => *kept = row,
            Some(_) => {}
            None => latest.push(row),
        }
    }
    if latest.is_empty() {
        return Ok(0);
    }
    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "INSERT INTO md_trade_corrections \
         (ts_event, instrument_id, source, exchange, ts_event_ns, ts_recv_ns, seq, kind, \
          orig_seq, orig_price, orig_size, corrected_seq, corrected_price, corrected_size) ",
    );
    qb.push_values(latest, |mut b, r| {
        let (seq, price, size) = match r.corrected {
            Some((seq, price, size)) => (Some(seq), Some(price), Some(size)),
            None => (None, None, None),
        };
        b.push_bind(r.ts_event)
            .push_bind(&r.instrument_id)
            .push_bind(r.source)
            .push_bind(&r.exchange)
            .push_bind(r.ts_event_ns)
            .push_bind(r.ts_recv_ns)
            .push_bind(r.seq)
            .push_bind(r.kind)
            .push_bind(r.orig_seq)
            .push_bind(r.orig_price)
            .push_bind(r.orig_size)
            .push_bind(seq)
            .push_bind(price)
            .push_bind(size);
    });
    qb.push(
        " ON CONFLICT (ts_event, instrument_id, source, exchange, orig_seq) DO UPDATE SET \
         ts_recv_ns = EXCLUDED.ts_recv_ns, seq = EXCLUDED.seq, kind = EXCLUDED.kind, \
         orig_price = EXCLUDED.orig_price, orig_size = EXCLUDED.orig_size, \
         corrected_seq = EXCLUDED.corrected_seq, corrected_price = EXCLUDED.corrected_price, \
         corrected_size = EXCLUDED.corrected_size \
         WHERE md_trade_corrections.ts_recv_ns < EXCLUDED.ts_recv_ns",
    );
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
