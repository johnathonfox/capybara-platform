//! Pure mapping from bus wire types to typed DB rows. Money parses through
//! `rust_decimal` (never f64); event-ns becomes a UTC timestamptz; uint64 `seq`
//! becomes a lossless NUMERIC via `Decimal`.

use chrono::{DateTime, Utc};
use contracts::proto::market::{
    Bar, CryptoMid, Quote, Trade, TradeCorrection, TradeCorrectionKind,
};
use marketdata::decimal::{parse_decimal, MoneyError};
use rust_decimal::Decimal;

fn ns_to_ts(ns: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_nanos(ns)
}

pub struct TradeRow {
    pub ts_event: DateTime<Utc>,
    pub instrument_id: String,
    pub source: i16,
    pub ts_event_ns: i64,
    pub ts_recv_ns: i64,
    pub price: Decimal,
    pub size: Decimal,
    pub seq: Decimal,
    /// `None` when the vendor sent no exchange (crypto).
    pub exchange: Option<String>,
    /// Alpaca's sale conditions and tape, verbatim (`F-25`).
    pub conditions: Vec<String>,
    pub tape: String,
    /// What the print may move on a minute bar (`marketdata::eligibility`),
    /// stored so a correction re-derives the bar by the aggregator's rules.
    pub bar_price: bool,
    pub bar_volume: bool,
}

pub fn trade_row(t: &Trade) -> Result<TradeRow, MoneyError> {
    let rule = marketdata::eligibility::minute_bar(&t.conditions, &t.tape);
    Ok(TradeRow {
        ts_event: ns_to_ts(t.ts_event_ns),
        instrument_id: t.instrument_id.clone(),
        source: t.source as i16,
        ts_event_ns: t.ts_event_ns,
        ts_recv_ns: t.ts_recv_ns,
        price: parse_decimal(&t.price)?,
        size: parse_decimal(&t.size)?,
        seq: Decimal::from(t.seq),
        exchange: Some(t.exchange.clone()).filter(|x| !x.is_empty()),
        conditions: t.conditions.clone(),
        tape: t.tape.clone(),
        bar_price: rule.price,
        bar_volume: rule.volume,
    })
}

pub struct TradeCorrectionRow {
    pub ts_event: DateTime<Utc>,
    pub instrument_id: String,
    pub source: i16,
    pub ts_event_ns: i64,
    pub ts_recv_ns: i64,
    pub kind: i16,
    pub orig_seq: Decimal,
    pub orig_price: Decimal,
    pub orig_size: Decimal,
    /// `(seq, price, size)` of the replacement print; `Some` exactly when
    /// `kind` is CORRECTED.
    pub corrected: Option<(Decimal, Decimal, Decimal)>,
    /// The exchange of the print amended; never empty.
    pub exchange: String,
    pub seq: Decimal,
}

/// Why a correction could not become a row.
#[derive(Debug, thiserror::Error)]
pub enum CorrectionRowError {
    #[error(transparent)]
    Money(#[from] MoneyError),
    #[error("trade correction kind {0} is not CORRECTED, CANCELED or ERRORED")]
    Kind(i32),
    #[error("trade correction names no exchange, so it names no print")]
    NoExchange,
}

pub fn trade_correction_row(c: &TradeCorrection) -> Result<TradeCorrectionRow, CorrectionRowError> {
    let corrected = match TradeCorrectionKind::try_from(c.kind) {
        Ok(TradeCorrectionKind::Corrected) => Some((
            Decimal::from(c.corrected_seq),
            parse_decimal(&c.corrected_price)?,
            parse_decimal(&c.corrected_size)?,
        )),
        Ok(TradeCorrectionKind::Canceled | TradeCorrectionKind::Errored) => None,
        _ => return Err(CorrectionRowError::Kind(c.kind)),
    };
    if c.exchange.is_empty() {
        return Err(CorrectionRowError::NoExchange);
    }
    Ok(TradeCorrectionRow {
        ts_event: ns_to_ts(c.ts_event_ns),
        instrument_id: c.instrument_id.clone(),
        source: c.source as i16,
        ts_event_ns: c.ts_event_ns,
        ts_recv_ns: c.ts_recv_ns,
        kind: c.kind as i16,
        orig_seq: Decimal::from(c.orig_seq),
        orig_price: parse_decimal(&c.orig_price)?,
        orig_size: parse_decimal(&c.orig_size)?,
        corrected,
        exchange: c.exchange.clone(),
        seq: Decimal::from(c.seq),
    })
}

pub struct QuoteRow {
    pub ts_event: DateTime<Utc>,
    pub instrument_id: String,
    pub source: i16,
    pub ts_event_ns: i64,
    pub ts_recv_ns: i64,
    pub bid_px: Decimal,
    pub bid_sz: Decimal,
    pub ask_px: Decimal,
    pub ask_sz: Decimal,
    pub seq: Decimal,
}

pub fn quote_row(q: &Quote) -> Result<QuoteRow, MoneyError> {
    Ok(QuoteRow {
        ts_event: ns_to_ts(q.ts_event_ns),
        instrument_id: q.instrument_id.clone(),
        source: q.source as i16,
        ts_event_ns: q.ts_event_ns,
        ts_recv_ns: q.ts_recv_ns,
        bid_px: parse_decimal(&q.bid_px)?,
        bid_sz: parse_decimal(&q.bid_sz)?,
        ask_px: parse_decimal(&q.ask_px)?,
        ask_sz: parse_decimal(&q.ask_sz)?,
        seq: Decimal::from(q.seq),
    })
}

pub struct BarRow {
    pub ts_open: DateTime<Utc>,
    pub instrument_id: String,
    pub span: String,
    pub source: i16,
    pub ts_open_ns: i64,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
    pub trade_count: i64,
}

pub fn bar_row(b: &Bar) -> Result<BarRow, MoneyError> {
    Ok(BarRow {
        ts_open: ns_to_ts(b.ts_open_ns),
        instrument_id: b.instrument_id.clone(),
        span: b.span.clone(),
        source: b.source as i16,
        ts_open_ns: b.ts_open_ns,
        open: parse_decimal(&b.open)?,
        high: parse_decimal(&b.high)?,
        low: parse_decimal(&b.low)?,
        close: parse_decimal(&b.close)?,
        volume: parse_decimal(&b.volume)?,
        trade_count: b.trade_count as i64,
    })
}

pub struct CryptoMidRow {
    pub ts: DateTime<Utc>,
    pub instrument_id: String,
    pub ts_ns: i64,
    pub mid: Decimal,
    pub venue_deviation_bps: Decimal,
    pub venue_count: i32,
}

pub fn crypto_mid_row(c: &CryptoMid) -> Result<CryptoMidRow, MoneyError> {
    Ok(CryptoMidRow {
        ts: ns_to_ts(c.ts_ns),
        instrument_id: c.instrument_id.clone(),
        ts_ns: c.ts_ns,
        mid: parse_decimal(&c.mid)?,
        venue_deviation_bps: parse_decimal(&c.venue_deviation_bps)?,
        venue_count: c.venue_count as i32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::proto::market::Source;

    fn sample_trade() -> Trade {
        Trade {
            instrument_id: "AAPL.US".to_string(),
            source: Source::Synth as i32,
            ts_event_ns: 1_700_000_000_000_000_000,
            ts_recv_ns: 1_700_000_000_000_000_100,
            price: "100.25".to_string(),
            size: "10".to_string(),
            seq: u64::MAX,
            exchange: "V".to_string(),
            conditions: vec!["@".to_string(), "I".to_string()],
            tape: "C".to_string(),
        }
    }

    #[test]
    fn trade_ns_becomes_utc_timestamp() {
        let r = trade_row(&sample_trade()).unwrap();
        assert_eq!(
            r.ts_event.timestamp_nanos_opt(),
            Some(1_700_000_000_000_000_000)
        );
    }

    #[test]
    fn trade_price_preserves_decimal_exactly() {
        let r = trade_row(&sample_trade()).unwrap();
        assert_eq!(r.price.to_string(), "100.25");
    }

    #[test]
    fn trade_source_maps_to_enum_smallint() {
        let r = trade_row(&sample_trade()).unwrap();
        assert_eq!(r.source, 7); // Source::Synth
    }

    /// `F-25`: an odd lot (`@ I`) is stored with its conditions, adding
    /// volume and moving no price.
    #[test]
    fn trade_keeps_its_conditions_and_bar_eligibility() {
        let r = trade_row(&sample_trade()).unwrap();
        assert_eq!(r.conditions, vec!["@".to_string(), "I".to_string()]);
        assert_eq!(r.tape, "C");
        assert_eq!((r.bar_price, r.bar_volume), (false, true));
    }

    #[test]
    fn trade_seq_is_lossless_for_max_u64() {
        let r = trade_row(&sample_trade()).unwrap();
        assert_eq!(r.seq.to_string(), u64::MAX.to_string());
    }

    #[test]
    fn bad_money_is_rejected_not_coerced() {
        let mut t = sample_trade();
        t.price = "not-a-number".to_string();
        assert!(trade_row(&t).is_err());
    }

    #[test]
    fn bar_maps_ohlcv_and_trade_count() {
        let b = Bar {
            instrument_id: "AAPL.US".to_string(),
            span: "1m".to_string(),
            ts_open_ns: 1_700_000_000_000_000_000,
            open: "99.99".to_string(),
            high: "100.25".to_string(),
            low: "99.97".to_string(),
            close: "100.25".to_string(),
            volume: "4183".to_string(),
            trade_count: 88,
            source: Source::Synth as i32,
        };
        let r = bar_row(&b).unwrap();
        assert_eq!(r.span, "1m");
        assert_eq!(r.open.to_string(), "99.99");
        assert_eq!(r.high.to_string(), "100.25");
        assert_eq!(r.low.to_string(), "99.97");
        assert_eq!(r.close.to_string(), "100.25");
        assert_eq!(r.volume.to_string(), "4183");
        assert_eq!(r.trade_count, 88);
    }

    #[test]
    fn a_correction_row_carries_the_replacement_and_a_cancel_does_not() {
        let corrected = TradeCorrection {
            instrument_id: "AAPL.US".into(),
            source: Source::AlpacaSip as i32,
            ts_event_ns: 1_700_000_000_000_000_000,
            kind: TradeCorrectionKind::Corrected as i32,
            orig_seq: 5,
            orig_price: "10.00".into(),
            orig_size: "3".into(),
            corrected_seq: 6,
            corrected_price: "10.50".into(),
            corrected_size: "3".into(),
            exchange: "V".into(),
            seq: 6,
            ..Default::default()
        };
        let r = trade_correction_row(&corrected).unwrap();
        assert_eq!((r.exchange.as_str(), r.seq.to_string()), ("V", "6".into()));
        let no_exchange = TradeCorrection {
            exchange: String::new(),
            ..corrected.clone()
        };
        assert!(matches!(
            trade_correction_row(&no_exchange),
            Err(CorrectionRowError::NoExchange)
        ));
        assert_eq!(r.kind, 1);
        let (seq, px, sz) = r.corrected.unwrap();
        assert_eq!(
            (seq.to_string(), px.to_string(), sz.to_string()),
            ("6".into(), "10.50".into(), "3".into())
        );

        let canceled = TradeCorrection {
            kind: TradeCorrectionKind::Canceled as i32,
            corrected_seq: 0,
            corrected_price: String::new(),
            corrected_size: String::new(),
            ..corrected.clone()
        };
        assert!(trade_correction_row(&canceled).unwrap().corrected.is_none());

        let unspecified = TradeCorrection {
            kind: 0,
            ..corrected
        };
        assert!(matches!(
            trade_correction_row(&unspecified),
            Err(CorrectionRowError::Kind(0))
        ));
    }

    #[test]
    fn quote_maps_bid_ask_without_transposition() {
        let q = Quote {
            instrument_id: "AAPL.US".to_string(),
            source: Source::AlpacaSip as i32,
            ts_event_ns: 1_700_000_000_000_000_000,
            ts_recv_ns: 1_700_000_000_000_000_100,
            bid_px: "10.00".to_string(),
            bid_sz: "1".to_string(),
            ask_px: "10.02".to_string(),
            ask_sz: "2".to_string(),
            seq: 123u64,
        };
        let r = quote_row(&q).unwrap();
        assert_eq!(
            r.ts_event.timestamp_nanos_opt(),
            Some(1_700_000_000_000_000_000)
        );
        assert_eq!(r.bid_px.to_string(), "10.00");
        assert_eq!(r.bid_sz.to_string(), "1");
        assert_eq!(r.ask_px.to_string(), "10.02");
        assert_eq!(r.ask_sz.to_string(), "2");
        assert_eq!(r.seq.to_string(), "123");
    }

    #[test]
    fn crypto_mid_maps_price_and_deviation_fields() {
        let c = CryptoMid {
            instrument_id: "BTC-USD.X".to_string(),
            ts_ns: 1_700_000_000_000_000_000,
            mid: "30000.50".to_string(),
            venue_deviation_bps: "1.5".to_string(),
            venue_count: 3,
        };
        let r = crypto_mid_row(&c).unwrap();
        assert_eq!(r.ts.timestamp_nanos_opt(), Some(1_700_000_000_000_000_000));
        assert_eq!(r.mid.to_string(), "30000.50");
        assert_eq!(r.venue_deviation_bps.to_string(), "1.5");
        assert_eq!(r.venue_count, 3);
    }
}
