//! Vendor-neutral facts. Money, sizes and ratios are `Decimal` and serialize
//! as decimal strings, like every other payload in the platform.

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::Serialize;

use crate::{SourceError, SourceResult, Vendor};

/// One row of the movers screener.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Mover {
    pub symbol: String,
    pub price: Decimal,
    pub change: Decimal,
    /// Percent, not a fraction: `155.64` means +155.64%.
    pub percent_change: Decimal,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Movers {
    pub gainers: Vec<Mover>,
    pub losers: Vec<Mover>,
    pub as_of: DateTime<Utc>,
    pub vendor: Vendor,
}

/// A completed daily bar, keyed by its New York session date.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DailyBar {
    pub symbol: String,
    pub session: NaiveDate,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    /// Shares. Can be fractional (Massive reports fractional-share volume).
    pub volume: Decimal,
    pub vwap: Option<Decimal>,
    pub trades: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QuoteFacts {
    pub bid: Decimal,
    pub ask: Decimal,
    pub bid_size: Decimal,
    pub ask_size: Decimal,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TradeFacts {
    pub price: Decimal,
    pub size: Decimal,
    pub at: DateTime<Utc>,
}

/// Latest state of one symbol. Every part is optional: a halted or thinly
/// traded name can lack any of them, and the vendor omits what it lacks.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    pub symbol: String,
    pub last_trade: Option<TradeFacts>,
    pub quote: Option<QuoteFacts>,
    /// The current (or, after the close, the just-finished) session.
    pub daily: Option<DailyBar>,
    pub prev_daily: Option<DailyBar>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NewsItem {
    pub vendor: Vendor,
    /// The outlet (Benzinga, Reuters, ...), as the vendor names it.
    pub publisher: Option<String>,
    /// Untrusted, cleaned and capped.
    pub headline: String,
    /// Untrusted, cleaned and capped.
    pub summary: Option<String>,
    pub url: Option<String>,
    pub published_at: DateTime<Utc>,
    pub symbols: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AssetInfo {
    pub symbol: String,
    /// `status == active`.
    pub active: bool,
    pub tradable: bool,
    /// `class == us_equity`.
    pub us_equity: bool,
    pub shortable: Option<bool>,
    pub easy_to_borrow: Option<bool>,
    pub fractionable: Option<bool>,
}

/// When in the day a company reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportTime {
    BeforeOpen,
    AfterClose,
    DuringMarket,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EarningsEvent {
    pub symbol: String,
    pub date: NaiveDate,
    pub time: ReportTime,
    pub eps_estimate: Option<Decimal>,
    pub revenue_estimate: Option<Decimal>,
    pub fiscal_quarter: Option<i64>,
    pub fiscal_year: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CompanyProfile {
    pub symbol: String,
    pub name: Option<String>,
    pub industry: Option<String>,
    pub exchange: Option<String>,
    pub country: Option<String>,
    /// USD. Converted from the vendor's unit (Finnhub reports millions).
    pub market_cap_usd: Option<Decimal>,
    /// Shares. Converted from the vendor's unit (Finnhub reports millions).
    pub shares_outstanding: Option<Decimal>,
    pub ipo: Option<NaiveDate>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MacroObservation {
    pub series: String,
    pub date: NaiveDate,
    /// `None` where the vendor has no value for that date (FRED's `"."`).
    pub value: Option<Decimal>,
}

/// The New York calendar date of a UTC instant. Daily bars are stamped at
/// New York midnight (04:00Z in summer, 05:00Z in winter), so this is their
/// session date.
pub fn ny_date(at: DateTime<Utc>) -> NaiveDate {
    at.with_timezone(&chrono_tz::America::New_York).date_naive()
}

/// Refuse a bar whose prices are not positive or whose high/low do not bound
/// it. Vendors do send such rows (bad prints, halts); passing one on would put
/// a nonsense ATR in front of the gate.
pub(crate) fn check_bar(vendor: Vendor, b: &DailyBar) -> SourceResult<()> {
    let positive = [b.open, b.high, b.low, b.close]
        .iter()
        .all(|p| *p > Decimal::ZERO);
    let bounded = b.low <= b.open.min(b.close) && b.high >= b.open.max(b.close);
    if !positive || !bounded || b.volume < Decimal::ZERO {
        return Err(SourceError::malformed(
            vendor,
            format!("{} {}: inconsistent bar", b.symbol, b.session),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use rust_decimal_macros::dec;

    #[test]
    fn ny_date_handles_both_offsets() {
        let summer = Utc.with_ymd_and_hms(2026, 10, 1, 4, 0, 0).unwrap();
        let winter = Utc.with_ymd_and_hms(2026, 12, 1, 5, 0, 0).unwrap();
        assert_eq!(
            ny_date(summer),
            NaiveDate::from_ymd_opt(2026, 10, 1).unwrap()
        );
        assert_eq!(
            ny_date(winter),
            NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
        );
        // 23:59 New York on the 1st is already the 2nd in UTC.
        let late = Utc.with_ymd_and_hms(2026, 10, 2, 3, 59, 0).unwrap();
        assert_eq!(ny_date(late), NaiveDate::from_ymd_opt(2026, 10, 1).unwrap());
    }

    fn bar(o: Decimal, h: Decimal, l: Decimal, c: Decimal) -> DailyBar {
        DailyBar {
            symbol: "X".into(),
            session: NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(),
            open: o,
            high: h,
            low: l,
            close: c,
            volume: dec!(1),
            vwap: None,
            trades: None,
        }
    }

    #[test]
    fn bar_checks() {
        assert!(check_bar(
            Vendor::Alpaca,
            &bar(dec!(10), dec!(11), dec!(9), dec!(10.5))
        )
        .is_ok());
        assert!(check_bar(Vendor::Alpaca, &bar(dec!(10), dec!(10), dec!(10), dec!(10))).is_ok());
        assert!(check_bar(Vendor::Alpaca, &bar(dec!(0), dec!(11), dec!(9), dec!(10))).is_err());
        assert!(check_bar(
            Vendor::Alpaca,
            &bar(dec!(10), dec!(10.2), dec!(9), dec!(10.5))
        )
        .is_err());
        assert!(check_bar(
            Vendor::Alpaca,
            &bar(dec!(10), dec!(11), dec!(10.1), dec!(10.5))
        )
        .is_err());
    }
}
