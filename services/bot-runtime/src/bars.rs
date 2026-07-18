//! Proto `Bar` (`md.bars.1m.v1`) → `spec_engine::Bar` conversion at the wire
//! boundary (decimal strings -> `Decimal`, `ts_open_ns` -> `ts_ns` — LESSONS:
//! parse to decimals at the boundary), and the `Universe::Static` symbol
//! filter. Pure; no I/O.

use std::str::FromStr;

use rust_decimal::Decimal;
use thiserror::Error;

#[derive(Debug, Error, PartialEq)]
pub enum ConvertError {
    #[error("field {0} is not a valid decimal: {1:?}")]
    BadDecimal(&'static str, String),
}

/// Convert one `md.bars.1m.v1` proto `Bar` into `spec_engine::Bar`.
pub fn proto_to_bar(
    proto: &contracts::proto::market::Bar,
) -> Result<spec_engine::Bar, ConvertError> {
    let parse = |field: &'static str, s: &str| {
        Decimal::from_str(s).map_err(|_| ConvertError::BadDecimal(field, s.to_string()))
    };
    Ok(spec_engine::Bar {
        open: parse("open", &proto.open)?,
        high: parse("high", &proto.high)?,
        low: parse("low", &proto.low)?,
        close: parse("close", &proto.close)?,
        volume: parse("volume", &proto.volume)?,
        ts_ns: proto.ts_open_ns,
    })
}

/// True if `instrument_id` is one of the spec's `Universe::Static` symbols —
/// bars for any other symbol on the shared `md.bars.1m.v1` topic are not
/// this strategy's concern and must be dropped before reaching the `Roller`.
pub fn in_universe(instrument_id: &str, symbols: &[String]) -> bool {
    symbols.iter().any(|s| s == instrument_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proto_bar(
        open: &str,
        high: &str,
        low: &str,
        close: &str,
        volume: &str,
        ts_open_ns: i64,
    ) -> contracts::proto::market::Bar {
        contracts::proto::market::Bar {
            instrument_id: "AAPL.US".to_string(),
            span: "1m".to_string(),
            ts_open_ns,
            open: open.to_string(),
            high: high.to_string(),
            low: low.to_string(),
            close: close.to_string(),
            volume: volume.to_string(),
            trade_count: 12,
            source: 1,
        }
    }

    #[test]
    fn converts_a_well_formed_bar() {
        let proto = proto_bar("10.00", "10.50", "9.90", "10.25", "1000", 60_000_000_000);
        let bar = proto_to_bar(&proto).unwrap();
        assert_eq!(bar.open, Decimal::new(1000, 2));
        assert_eq!(bar.high, Decimal::new(1050, 2));
        assert_eq!(bar.low, Decimal::new(990, 2));
        assert_eq!(bar.close, Decimal::new(1025, 2));
        assert_eq!(bar.volume, Decimal::from(1000));
        assert_eq!(bar.ts_ns, 60_000_000_000);
    }

    #[test]
    fn rejects_a_non_decimal_close() {
        let proto = proto_bar("10.00", "10.50", "9.90", "not-a-number", "1000", 0);
        assert_eq!(
            proto_to_bar(&proto),
            Err(ConvertError::BadDecimal(
                "close",
                "not-a-number".to_string()
            ))
        );
    }

    #[test]
    fn in_universe_matches_an_exact_symbol() {
        let symbols = vec!["AAPL.US".to_string(), "BTC-USD.X".to_string()];
        assert!(in_universe("AAPL.US", &symbols));
        assert!(!in_universe("MSFT.US", &symbols));
    }

    #[test]
    fn in_universe_is_false_for_an_empty_symbol_list() {
        assert!(!in_universe("AAPL.US", &[]));
    }
}
