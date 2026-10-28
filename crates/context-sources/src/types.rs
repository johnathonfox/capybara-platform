//! Vendor-neutral facts. Money, sizes and ratios are `Decimal` and serialize
//! as decimal strings, like every other payload in the platform.

use chrono::{DateTime, NaiveDate, NaiveTime, TimeZone, Utc};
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

/// One session's close and volume, as a whole-market snapshot states them.
/// No date: Massive's snapshot bars carry none (`day` is today's session,
/// `prev_day` the previous one).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionTotals {
    pub close: Decimal,
    /// Shares. Can be fractional (Massive's previous-session volume is).
    pub volume: Decimal,
}

/// One ticker of a vendor's whole-market snapshot (#228). Like [`Snapshot`],
/// every part is optional.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MarketSnapshot {
    pub symbol: String,
    pub last_trade: Option<TradeFacts>,
    pub quote: Option<QuoteFacts>,
    /// Today's session so far; all zeros before the open on Massive.
    pub day: Option<SessionTotals>,
    /// The previous session. On Massive it is split-adjusted to today's
    /// shares (measured on 2026-10-19's ex-dates).
    pub prev_day: Option<SessionTotals>,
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
    /// The vendor's own label for the queried symbol, where the vendor has
    /// one (Massive's `insights`). A closed enum, never text: the vendor's
    /// reasoning prose is dropped at the boundary.
    pub sentiment: Option<NewsSentiment>,
}

/// A vendor's sentiment label for one symbol in one article.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NewsSentiment {
    Positive,
    Neutral,
    Negative,
}

impl NewsSentiment {
    /// `positive`, `neutral` or `negative`; anything else is no label.
    pub fn parse(label: &str) -> Option<Self> {
        match label {
            "positive" => Some(Self::Positive),
            "neutral" => Some(Self::Neutral),
            "negative" => Some(Self::Negative),
            _ => None,
        }
    }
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

/// One asset in the broker's list of active US equities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedAsset {
    pub symbol: String,
    /// The broker's listing venue as it names it (`NASDAQ`, `NYSE`, `ARCA`,
    /// `BATS`, `AMEX`, `OTC`, or a code newer than the client).
    pub exchange: String,
    pub tradable: bool,
    /// The security's name as the broker states it (`NVIDIA Corporation
    /// Common Stock`). Reference data, passed through as sent.
    pub name: Option<String>,
    /// Whether the broker will take a short sale in it. Only `Some(true)`
    /// means shortable: `None` is unknown, and a caller must treat it as not
    /// shortable. Shortability is per asset and changes over time.
    pub shortable: Option<bool>,
    /// Whether the broker rates it easy to borrow. Alpaca deprecated the
    /// field (sunset 2026-09-22) but still sends it; `None` when it stops.
    pub easy_to_borrow: Option<bool>,
}

/// One ticker in a vendor's reference list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedTicker {
    pub symbol: String,
    /// The vendor's security type code as sent (Massive: `CS`, `ETF`, `ADRC`,
    /// `PFD`, `UNIT`, `WARRANT`, `RIGHT`, ...). A vendor fact, not a verdict:
    /// Massive's `UNIT` covers SPAC units and partnership common units alike.
    pub security_type: Option<String>,
    /// The vendor's primary exchange (Massive: a MIC such as `XNAS`).
    pub primary_exchange: Option<String>,
}

/// Size and industry facts for one ticker, each `None` where the vendor sends
/// none (an ETF has no market cap, a new SPAC unit no share count).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TickerFacts {
    pub symbol: String,
    /// The market of the record the vendor answered with (`stocks`, `otc`).
    /// It can differ from the listing asked about: Massive answers `ET` with
    /// an OTC record.
    pub market: Option<String>,
    pub security_type: Option<String>,
    /// USD, as the vendor states it.
    pub market_cap_usd: Option<Decimal>,
    /// The share class's own count (BRK.B's, not Berkshire's).
    pub share_class_shares_outstanding: Option<u64>,
    /// The company's weighted count across classes.
    pub weighted_shares_outstanding: Option<u64>,
    /// Standard Industrial Classification code. `6770` is blank-check
    /// companies, which is what tells a SPAC's unit from a partnership's.
    pub sic_code: Option<String>,
}

/// The kinds of corporate action that reprice or retire a symbol's shares, so
/// that its daily bars around one cannot be read as ordinary trading (F-44 D,
/// the swing funnel's `corporate_action` rule). Cash dividends, name changes
/// and rights distributions are not among them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CorporateActionKind {
    ReverseSplit,
    ForwardSplit,
    UnitSplit,
    StockDividend,
    SpinOff,
    CashMerger,
    StockMerger,
    StockAndCashMerger,
    Redemption,
    WorthlessRemoval,
}

impl CorporateActionKind {
    /// Every kind, in declaration order.
    pub const ALL: [Self; 10] = [
        Self::ReverseSplit,
        Self::ForwardSplit,
        Self::UnitSplit,
        Self::StockDividend,
        Self::SpinOff,
        Self::CashMerger,
        Self::StockMerger,
        Self::StockAndCashMerger,
        Self::Redemption,
        Self::WorthlessRemoval,
    ];

    /// The vendor's name for the type (`reverse_split`), which is also how
    /// it serializes.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReverseSplit => "reverse_split",
            Self::ForwardSplit => "forward_split",
            Self::UnitSplit => "unit_split",
            Self::StockDividend => "stock_dividend",
            Self::SpinOff => "spin_off",
            Self::CashMerger => "cash_merger",
            Self::StockMerger => "stock_merger",
            Self::StockAndCashMerger => "stock_and_cash_merger",
            Self::Redemption => "redemption",
            Self::WorthlessRemoval => "worthless_removal",
        }
    }
}

/// One corporate action, reduced to what decides whether a symbol's bars
/// can be read across it: which symbols, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CorporateAction {
    /// The vendor's id for the action.
    pub id: String,
    pub kind: CorporateActionKind,
    /// The action's own date, the one the vendor's model carries for its
    /// kind (slice 0's captures):
    /// - the ex-date for forward and reverse splits, spin-offs and stock
    ///   dividends;
    /// - the effective date for unit splits and the three mergers;
    /// - the payable date, else the processing date, for redemptions;
    /// - the processing date for worthless removals, which carry no other.
    pub date: NaiveDate,
    /// When the vendor processed it, which is what its endpoint selects on.
    /// Slice 0 measured it up to 22 days after `date` and one day before.
    pub process_date: NaiveDate,
    /// Every symbol the action names except an acquirer, de-duplicated and
    /// sorted: an acquirer's own shares carry on. A merger whose acquirer and
    /// acquiree are the same symbol (a fund reorganization) still names it,
    /// as the acquiree. A reverse split that renames names only its old
    /// ticker: the wire's `new_symbol` is not in the SDK's model.
    pub symbols: Vec<String>,
    /// The merger's acquirer as the vendor names it (`acquirer_symbol`), so
    /// a reader can tell a fund reorganization (acquirer == acquiree) from a
    /// takeover. `None` for every kind but the three mergers, and for a
    /// merger that names none: a cash merger may have no acquirer symbol (an
    /// unlisted or private buyer). An empty name reads as `None`.
    pub acquirer: Option<String>,
    /// A forward or reverse split's ratio as the vendor states it; `None`
    /// for every other kind. Daily bars come split-adjusted to the day they
    /// are read, so a replay of a session before the split needs the ratio
    /// to read them on that session's basis (F-44 D slice 3's dry run).
    pub rates: Option<SplitRates>,
}

/// A split's ratio: `old_rate` shares before it became `new_rate` after it
/// (a 1-for-60 reverse split is 60 to 1, a 3-for-1 forward split 1 to 3).
/// A price on the old basis times `new_rate / old_rate` is on the new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SplitRates {
    pub old_rate: Decimal,
    pub new_rate: Decimal,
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
    /// The reported figures, once the vendor has them.
    pub eps_actual: Option<Decimal>,
    pub revenue_actual: Option<Decimal>,
}

impl EarningsEvent {
    /// Whether this report is already out at `now` (operator 2026-10-28: "if
    /// it's issued read the sentiment and allow the trade"). An issued report
    /// is a past catalyst, not upcoming risk:
    /// - the vendor has actual figures (only when `trust_actuals`: a replay of
    ///   a past session reads today's calendar, whose actuals came later);
    /// - its New York date is before today's;
    /// - it is today's, before the open, and the session has opened (09:30);
    /// - it is today's, during market hours, and the session has closed.
    ///
    /// An after-close or untimed report dated today stays upcoming until the
    /// next day: nothing says when it lands.
    pub fn issued_at(&self, now: DateTime<Utc>, trust_actuals: bool) -> bool {
        if trust_actuals && (self.eps_actual.is_some() || self.revenue_actual.is_some()) {
            return true;
        }
        let local = now.with_timezone(&chrono_tz::America::New_York);
        let today = local.date_naive();
        if self.date != today {
            return self.date < today;
        }
        let at = |h, m| NaiveTime::from_hms_opt(h, m, 0).expect("valid time");
        match self.time {
            ReportTime::BeforeOpen => local.time() >= at(9, 30),
            ReportTime::DuringMarket => local.time() >= at(16, 0),
            ReportTime::AfterClose | ReportTime::Unknown => false,
        }
    }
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

/// The last second of the New York calendar day `day`, as a UTC instant:
/// 03:59:59Z the next morning in summer, 04:59:59Z in winter. As a bars
/// request's `end` it keeps `day`'s bar (stamped at `day`'s New York
/// midnight) and every earlier one, and nothing after.
pub fn ny_end_of_day(day: NaiveDate) -> DateTime<Utc> {
    let last = day.and_time(NaiveTime::from_hms_opt(23, 59, 59).expect("valid time"));
    chrono_tz::America::New_York
        .from_local_datetime(&last)
        // New York's clocks change at 02:00, so 23:59:59 always exists exactly
        // once. Resolving rather than unwrapping keeps this total; the
        // fallback (the same wall time read as UTC, hours earlier) still ends
        // after `day`'s bar.
        .earliest()
        .map(|t| t.with_timezone(&Utc))
        .unwrap_or_else(|| last.and_utc())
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

    fn report(date: &str, time: ReportTime, actual: bool) -> EarningsEvent {
        EarningsEvent {
            symbol: "SOFI".into(),
            date: date.parse().unwrap(),
            time,
            eps_estimate: Some(Decimal::new(11, 2)),
            revenue_estimate: None,
            fiscal_quarter: Some(3),
            fiscal_year: Some(2026),
            eps_actual: actual.then(|| Decimal::new(12, 2)),
            revenue_actual: None,
        }
    }

    /// New York wall time on 2026-10-27 (EDT, UTC-4), as UTC.
    fn ny(h: u32, m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 27, 4, 0, 0).unwrap()
            + chrono::Duration::hours(i64::from(h))
            + chrono::Duration::minutes(i64::from(m))
    }

    #[test]
    fn a_report_is_issued_once_its_time_has_passed_or_the_vendor_has_actuals() {
        use ReportTime::*;
        // Before the open on its own day: out from 09:30, not at 09:29.
        let bmo = report("2026-10-27", BeforeOpen, false);
        assert!(!bmo.issued_at(ny(9, 29), true));
        assert!(bmo.issued_at(ny(9, 30), true));
        // During market: out once the session closes.
        let dmh = report("2026-10-27", DuringMarket, false);
        assert!(!dmh.issued_at(ny(15, 59), true));
        assert!(dmh.issued_at(ny(16, 0), true));
        // After the close, or untimed: upcoming all day, out the next day.
        for time in [AfterClose, Unknown] {
            let e = report("2026-10-27", time, false);
            assert!(!e.issued_at(ny(23, 0), true), "{time:?}");
            let next_day = Utc.with_ymd_and_hms(2026, 10, 28, 13, 0, 0).unwrap();
            assert!(e.issued_at(next_day, true), "{time:?}");
        }
        // Any earlier date is issued; any later one is not.
        assert!(report("2026-10-26", AfterClose, false).issued_at(ny(8, 0), true));
        assert!(!report("2026-10-28", BeforeOpen, false).issued_at(ny(23, 0), true));
        // The vendor's actuals say so before the clock does (a 07:00 report at
        // an 08:30 scan), unless the caller is replaying the past.
        let reported = report("2026-10-27", BeforeOpen, true);
        assert!(reported.issued_at(ny(8, 30), true));
        assert!(!reported.issued_at(ny(8, 30), false));
        // The date is New York's: 01:00Z on the 28th is still the 27th there.
        let late = Utc.with_ymd_and_hms(2026, 10, 28, 1, 0, 0).unwrap();
        assert!(!report("2026-10-27", AfterClose, false).issued_at(late, true));
    }

    #[test]
    fn only_the_three_known_labels_parse() {
        assert_eq!(
            NewsSentiment::parse("positive"),
            Some(NewsSentiment::Positive)
        );
        assert_eq!(
            NewsSentiment::parse("neutral"),
            Some(NewsSentiment::Neutral)
        );
        assert_eq!(
            NewsSentiment::parse("negative"),
            Some(NewsSentiment::Negative)
        );
        for other in ["Positive", "mixed", "", "positive "] {
            assert_eq!(NewsSentiment::parse(other), None, "{other:?}");
        }
    }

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

    /// 23:59:59 New York is 04:59:59Z under EST and 03:59:59Z under EDT. In
    /// 2026 the clocks go forward on 03-08 and back on 11-01.
    #[test]
    fn ny_end_of_day_follows_the_clock_changes() {
        let at = |m, d, h| Utc.with_ymd_and_hms(2026, m, d, h, 59, 59).unwrap();
        let day = |m, d| NaiveDate::from_ymd_opt(2026, m, d).unwrap();
        // Spring: a Friday under EST; the change day and the Monday under EDT.
        assert_eq!(ny_end_of_day(day(3, 6)), at(3, 7, 4));
        assert_eq!(ny_end_of_day(day(3, 8)), at(3, 9, 3));
        assert_eq!(ny_end_of_day(day(3, 9)), at(3, 10, 3));
        // Autumn: a Friday under EDT; the change day and the Monday under EST.
        assert_eq!(ny_end_of_day(day(10, 30)), at(10, 31, 3));
        assert_eq!(ny_end_of_day(day(11, 1)), at(11, 2, 4));
        assert_eq!(ny_end_of_day(day(11, 2)), at(11, 3, 4));
        // The day's own New York date is inside the bound; one second later
        // is the next day.
        for d in [day(3, 6), day(3, 8), day(10, 22), day(10, 30), day(11, 1)] {
            let end = ny_end_of_day(d);
            assert_eq!(ny_date(end), d);
            assert_eq!(
                ny_date(end + chrono::Duration::seconds(1)),
                d.succ_opt().unwrap()
            );
        }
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
