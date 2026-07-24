//! Map `spec_engine::Bar` (Decimal OHLCV) to a JSON-friendly view with decimal
//! strings — money is never a float on the wire.
use serde::Serialize;
use spec_engine::Bar;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BarView {
    pub ts_ns: i64,
    pub open: String,
    pub high: String,
    pub low: String,
    pub close: String,
    pub volume: String,
}

pub fn bar_to_view(b: &Bar) -> BarView {
    BarView {
        ts_ns: b.ts_ns,
        open: b.open.to_string(),
        high: b.high.to_string(),
        low: b.low.to_string(),
        close: b.close.to_string(),
        volume: b.volume.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    #[test]
    fn renders_ohlcv_as_decimal_strings() {
        let b = Bar {
            open: Decimal::new(100, 0),
            high: Decimal::new(1105, 1),
            low: Decimal::new(99, 0),
            close: Decimal::new(101, 0),
            volume: Decimal::new(5, 0),
            ts_ns: 7,
        };
        let v = bar_to_view(&b);
        assert_eq!(v.high, "110.5");
        assert_eq!(v.ts_ns, 7);
    }
}
