//! `universe-facts` (#226): nightly reference data for the scanner's universe.
//!
//! One row per symbol the scanner may scan (tradable on one of its major
//! exchanges, by Alpaca's list), with what the vendors say about it:
//! - Massive's security type (`CS`, `ETF`, `ADRC`, `UNIT`, ...);
//! - its market cap, the share class's shares outstanding, and the SIC code;
//! - a cap tier derived from the cap;
//! - a 20-session average daily volume from Massive's whole-market grouped
//!   daily bars.
//!
//! A fact a vendor does not send is `None` (NULL), never zero or a default. A
//! missing cap is not a nano-cap, and a fund with no cap is not unranked by
//! size.
//!
//! The type is stored as the vendor sends it, not as a verdict. Massive types
//! partnership units (MNR, a $1.8B partnership) `UNIT` just like SPAC units
//! (ZKPU); the SIC code (6770, blank checks) is what tells them apart. Which
//! types a board shows is the consumer's call (#229).
//!
//! This file is the pure core. `main.rs` makes the vendor calls, [`store`]
//! writes the Postgres table, and [`cache`] writes the Redis hash the scanner
//! reads.

pub mod cache;
pub mod store;

use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;
use common::session::UsSessionPhase;
use context_sources::{DailyBar, ListedAsset, ListedTicker, TickerFacts};
use rust_decimal::Decimal;
use serde::Serialize;

/// Sessions in the average-volume baseline: the "20" in ADV20.
pub const ADV_SESSIONS: usize = 20;

/// Market-cap bands (#226): nano under $50M, micro under $300M, small under
/// $2B, mid under $10B, large from $10B.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CapTier {
    Nano,
    Micro,
    Small,
    Mid,
    Large,
}

impl CapTier {
    pub fn of(market_cap_usd: Decimal) -> Self {
        let m = Decimal::from(1_000_000);
        if market_cap_usd < Decimal::from(50) * m {
            Self::Nano
        } else if market_cap_usd < Decimal::from(300) * m {
            Self::Micro
        } else if market_cap_usd < Decimal::from(2_000) * m {
            Self::Small
        } else if market_cap_usd < Decimal::from(10_000) * m {
            Self::Mid
        } else {
            Self::Large
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nano => "nano",
            Self::Micro => "micro",
            Self::Small => "small",
            Self::Mid => "mid",
            Self::Large => "large",
        }
    }
}

/// The newest day whose grouped bars can be final, given New York's date and
/// the session phase now: today once the extended session has closed (or
/// before it opens, when today simply has no bars yet), else the day before.
/// A run started mid-session (the deploy's first run) must not count today's
/// half-built bar as a day of volume.
pub fn newest_final_day(today_ny: NaiveDate, phase: UsSessionPhase) -> NaiveDate {
    match phase {
        UsSessionPhase::Closed => today_ny,
        UsSessionPhase::PreMarket | UsSessionPhase::Regular | UsSessionPhase::AfterHours => {
            today_ny.pred_opt().unwrap_or(today_ny)
        }
    }
}

/// Per-symbol volume over the sessions added so far, newest first.
#[derive(Debug, Default)]
pub struct VolumeBaseline {
    sessions: Vec<NaiveDate>,
    /// symbol -> (total volume, sessions it printed in, the last session counted).
    totals: HashMap<String, (Decimal, usize, NaiveDate)>,
}

impl VolumeBaseline {
    /// Add one session's whole-market bars. A session added twice, or a
    /// symbol listed twice in one session, counts once.
    pub fn add_session(&mut self, session: NaiveDate, bars: &[DailyBar]) {
        if self.sessions.contains(&session) {
            return;
        }
        self.sessions.push(session);
        self.sessions.sort_by(|a, b| b.cmp(a));
        for bar in bars {
            let e = self
                .totals
                .entry(bar.symbol.clone())
                .or_insert((Decimal::ZERO, 0, session));
            if e.1 > 0 && e.2 == session {
                continue;
            }
            e.0 += bar.volume;
            e.1 += 1;
            e.2 = session;
        }
    }

    /// Sessions added, newest first.
    pub fn sessions(&self) -> &[NaiveDate] {
        &self.sessions
    }

    /// The mean daily volume over [`ADV_SESSIONS`] sessions. `None` unless
    /// exactly that many sessions were added and the symbol printed in every
    /// one. A symbol that missed a day (a halt, a new listing) has no 20-day
    /// baseline, and zero-filling the missing day would invent one.
    pub fn adv20(&self, symbol: &str) -> Option<Decimal> {
        if self.sessions.len() != ADV_SESSIONS {
            return None;
        }
        let (total, n, _) = self.totals.get(symbol)?;
        (*n == ADV_SESSIONS).then(|| *total / Decimal::from(ADV_SESSIONS as u64))
    }
}

/// One symbol's facts.
#[derive(Debug, Clone, PartialEq)]
pub struct Fact {
    pub symbol: String,
    /// Alpaca's venue (`NASDAQ`, `NYSE`, ...), the same one the scanner reads.
    pub exchange: String,
    /// Massive's security type, as sent.
    pub asset_class: Option<String>,
    pub market_cap_usd: Option<Decimal>,
    /// The share class's own count (BRK.B's, not Berkshire's).
    pub shares_outstanding: Option<u64>,
    pub cap_tier: Option<CapTier>,
    pub sic_code: Option<String>,
    pub adv20: Option<Decimal>,
}

/// The assets facts are kept for: the scanner's universe BEFORE #225's
/// exclusions (tradable, on one of its major exchanges), sorted by symbol,
/// each once. A warrant still gets its row: leaving it off the board is the
/// scanner's decision, and its type here is evidence for that decision.
pub fn universe(assets: &[ListedAsset]) -> Vec<&ListedAsset> {
    let mut out: Vec<&ListedAsset> = assets
        .iter()
        .filter(|a| a.tradable && scanner::universe::MAJOR_EXCHANGES.contains(&a.exchange.as_str()))
        .collect();
    out.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    out.dedup_by(|a, b| a.symbol == b.symbol);
    out
}

/// Whether a details record describes the listing asked about. Massive
/// answers some listed symbols with an OTC record (`ET` on 2026-10-17), and
/// that record's figures belong to another line, so only a `stocks` record
/// is used.
pub fn describes_listing(d: &TickerFacts) -> bool {
    d.market.as_deref() == Some("stocks")
}

/// Join the universe to the vendor facts, one [`Fact`] per symbol.
pub fn build(
    universe: &[&ListedAsset],
    types: &HashMap<String, ListedTicker>,
    details: &HashMap<String, TickerFacts>,
    volume: &VolumeBaseline,
) -> Vec<Fact> {
    universe
        .iter()
        .map(|a| {
            let d = details.get(&a.symbol).filter(|d| describes_listing(d));
            let market_cap_usd = d.and_then(|d| d.market_cap_usd);
            Fact {
                symbol: a.symbol.clone(),
                exchange: a.exchange.clone(),
                asset_class: types.get(&a.symbol).and_then(|t| t.security_type.clone()),
                market_cap_usd,
                shares_outstanding: d.and_then(|d| d.share_class_shares_outstanding),
                cap_tier: market_cap_usd.map(CapTier::of),
                sic_code: d.and_then(|d| d.sic_code.clone()),
                adv20: volume.adv20(&a.symbol),
            }
        })
        .collect()
}

/// What a run produced, for its log line.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub rows: usize,
    /// Rows the vendor's type list knew (the rest are spelled differently
    /// there: NYSE preferreds and rights, mostly).
    pub typed: usize,
    pub with_cap: usize,
    pub with_shares: usize,
    pub with_sic: usize,
    pub with_adv20: usize,
    pub by_class: BTreeMap<String, usize>,
    pub by_tier: BTreeMap<&'static str, usize>,
}

pub fn summarize(facts: &[Fact]) -> Summary {
    let mut s = Summary {
        rows: facts.len(),
        ..Summary::default()
    };
    for f in facts {
        s.typed += usize::from(f.asset_class.is_some());
        s.with_cap += usize::from(f.market_cap_usd.is_some());
        s.with_shares += usize::from(f.shares_outstanding.is_some());
        s.with_sic += usize::from(f.sic_code.is_some());
        s.with_adv20 += usize::from(f.adv20.is_some());
        if let Some(c) = &f.asset_class {
            *s.by_class.entry(c.clone()).or_default() += 1;
        }
        if let Some(t) = f.cap_tier {
            *s.by_tier.entry(t.as_str()).or_default() += 1;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use rust_decimal_macros::dec;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn bar(symbol: &str, session: NaiveDate, volume: Decimal) -> DailyBar {
        DailyBar {
            symbol: symbol.to_string(),
            session,
            open: dec!(1),
            high: dec!(1),
            low: dec!(1),
            close: dec!(1),
            volume,
            vwap: None,
            trades: None,
        }
    }

    fn asset(symbol: &str, exchange: &str, tradable: bool) -> ListedAsset {
        ListedAsset {
            symbol: symbol.to_string(),
            exchange: exchange.to_string(),
            tradable,
            name: None,
            shortable: None,
            easy_to_borrow: None,
        }
    }

    fn sessions(n: usize) -> Vec<NaiveDate> {
        (0..n as i64)
            .map(|i| d(2026, 9, 1) + chrono::Duration::days(i))
            .collect()
    }

    #[test]
    fn cap_tiers_follow_the_issues_bands_at_each_boundary() {
        let m = |n: i64| Decimal::from(n) * dec!(1_000_000);
        assert_eq!(CapTier::of(dec!(0)), CapTier::Nano);
        assert_eq!(CapTier::of(m(50) - dec!(1)), CapTier::Nano);
        assert_eq!(CapTier::of(m(50)), CapTier::Micro);
        assert_eq!(CapTier::of(m(300) - dec!(0.01)), CapTier::Micro);
        assert_eq!(CapTier::of(m(300)), CapTier::Small);
        assert_eq!(CapTier::of(m(2_000)), CapTier::Mid);
        assert_eq!(CapTier::of(m(10_000) - dec!(1)), CapTier::Mid);
        assert_eq!(CapTier::of(m(10_000)), CapTier::Large);
        // The captured AAPL and MNR caps (2026-10-17).
        assert_eq!(CapTier::of(dec!(4991209560000)), CapTier::Large);
        assert_eq!(CapTier::of(dec!(1809717338.96)), CapTier::Small);
    }

    proptest! {
        /// A larger cap is never a smaller tier.
        #[test]
        fn cap_tier_is_monotone(a in 0u64..50_000_000_000_000, b in 0u64..50_000_000_000_000) {
            let (lo, hi) = (a.min(b), a.max(b));
            prop_assert!(CapTier::of(Decimal::from(lo)) <= CapTier::of(Decimal::from(hi)));
        }
    }

    #[test]
    fn a_session_still_trading_is_not_counted() {
        let fri = d(2026, 10, 16);
        assert_eq!(newest_final_day(fri, UsSessionPhase::Closed), fri);
        for open in [
            UsSessionPhase::PreMarket,
            UsSessionPhase::Regular,
            UsSessionPhase::AfterHours,
        ] {
            assert_eq!(newest_final_day(fri, open), d(2026, 10, 15), "{open:?}");
        }
    }

    #[test]
    fn adv20_is_the_mean_over_twenty_sessions_the_symbol_printed_in() {
        let mut v = VolumeBaseline::default();
        for (i, s) in sessions(ADV_SESSIONS).into_iter().enumerate() {
            // Fractional, as Massive sends them.
            let vol = Decimal::from(1_000 * (i as i64 + 1)) + dec!(0.5);
            v.add_session(s, &[bar("AAA", s, vol)]);
        }
        // (1000 + 2000 + ... + 20000) / 20 + 0.5 = 10500.5
        assert_eq!(v.adv20("AAA"), Some(dec!(10500.5)));
        assert_eq!(v.sessions()[0], d(2026, 9, 20), "newest first");
    }

    #[test]
    fn a_symbol_that_missed_a_session_has_no_baseline() {
        let mut v = VolumeBaseline::default();
        for (i, s) in sessions(ADV_SESSIONS).into_iter().enumerate() {
            let mut bars = vec![bar("FULL", s, dec!(100))];
            if i != 7 {
                bars.push(bar("GAP", s, dec!(100)));
            }
            v.add_session(s, &bars);
        }
        assert_eq!(v.adv20("FULL"), Some(dec!(100)));
        assert_eq!(v.adv20("GAP"), None, "a missing day is not a zero day");
        assert_eq!(v.adv20("NEVER"), None);
    }

    #[test]
    fn fewer_than_twenty_sessions_is_no_baseline_for_anyone() {
        let mut v = VolumeBaseline::default();
        for s in sessions(ADV_SESSIONS - 1) {
            v.add_session(s, &[bar("AAA", s, dec!(100))]);
        }
        assert_eq!(v.adv20("AAA"), None);
    }

    #[test]
    fn a_session_or_a_row_seen_twice_counts_once() {
        let mut v = VolumeBaseline::default();
        let all = sessions(ADV_SESSIONS);
        for &s in &all {
            v.add_session(s, &[bar("AAA", s, dec!(100)), bar("AAA", s, dec!(900))]);
        }
        v.add_session(all[0], &[bar("AAA", all[0], dec!(1_000_000))]);
        assert_eq!(v.sessions().len(), ADV_SESSIONS);
        assert_eq!(v.adv20("AAA"), Some(dec!(100)));
    }

    #[test]
    fn the_universe_is_the_scanners_venues_before_its_exclusions() {
        let assets = vec![
            asset("ZM", "NASDAQ", true),
            asset("CDIOW", "NASDAQ", true),
            asset("AAPL", "NASDAQ", true),
            asset("AAPL", "NASDAQ", true),
            asset("BRK.B", "NYSE", true),
            asset("SOXL", "ARCA", true),
            asset("OTCX", "OTC", true),
            asset("HALT", "NYSE", false),
        ];
        let u: Vec<&str> = universe(&assets)
            .iter()
            .map(|a| a.symbol.as_str())
            .collect();
        assert_eq!(u, vec!["AAPL", "BRK.B", "CDIOW", "SOXL", "ZM"]);
    }

    fn details(symbol: &str, market: &str, cap: Option<Decimal>) -> TickerFacts {
        TickerFacts {
            symbol: symbol.to_string(),
            market: Some(market.to_string()),
            security_type: Some("CS".to_string()),
            market_cap_usd: cap,
            share_class_shares_outstanding: cap.map(|_| 1_000),
            weighted_shares_outstanding: None,
            sic_code: Some("3571".to_string()),
        }
    }

    #[test]
    fn facts_absent_from_the_vendor_are_absent_never_defaulted() {
        let assets = vec![
            asset("AAPL", "NASDAQ", true),
            asset("SOXL", "ARCA", true),
            asset("BAC.PRL", "NYSE", true),
        ];
        let u = universe(&assets);
        let types: HashMap<String, ListedTicker> = [("AAPL", "CS"), ("SOXL", "ETF")]
            .into_iter()
            .map(|(s, t)| {
                (
                    s.to_string(),
                    ListedTicker {
                        symbol: s.to_string(),
                        security_type: Some(t.to_string()),
                        primary_exchange: None,
                    },
                )
            })
            .collect();
        let mut det = HashMap::new();
        det.insert(
            "AAPL".to_string(),
            details("AAPL", "stocks", Some(dec!(4991209560000))),
        );
        det.insert("SOXL".to_string(), details("SOXL", "stocks", None));
        let facts = build(&u, &types, &det, &VolumeBaseline::default());

        let aapl = &facts[0];
        assert_eq!(aapl.symbol, "AAPL");
        assert_eq!(aapl.asset_class.as_deref(), Some("CS"));
        assert_eq!(aapl.cap_tier, Some(CapTier::Large));
        assert_eq!(aapl.shares_outstanding, Some(1_000));
        assert_eq!(aapl.adv20, None, "no sessions added");

        // BAC.PRL: in Alpaca's list, not in Massive's (spelled differently).
        let pfd = &facts[1];
        assert_eq!(pfd.symbol, "BAC.PRL");
        assert_eq!(pfd.exchange, "NYSE");
        assert_eq!(
            (
                &pfd.asset_class,
                pfd.market_cap_usd,
                pfd.cap_tier,
                &pfd.sic_code
            ),
            (&None, None, None, &None)
        );

        // SOXL: an ETF with no cap has no tier, not a nano tier.
        let soxl = &facts[2];
        assert_eq!(soxl.asset_class.as_deref(), Some("ETF"));
        assert_eq!((soxl.market_cap_usd, soxl.cap_tier), (None, None));
    }

    #[test]
    fn a_details_record_from_another_market_is_not_used() {
        let assets = vec![asset("ET", "NYSE", true)];
        let u = universe(&assets);
        let mut det = HashMap::new();
        det.insert(
            "ET".to_string(),
            details("ET", "otc", Some(dec!(60_000_000_000))),
        );
        let et = &build(&u, &HashMap::new(), &det, &VolumeBaseline::default())[0];
        assert_eq!(
            (
                et.market_cap_usd,
                et.cap_tier,
                et.shares_outstanding,
                &et.sic_code
            ),
            (None, None, None, &None)
        );
    }

    #[test]
    fn the_summary_counts_what_is_present() {
        let f = |c: Option<&str>, cap: Option<Decimal>, adv: Option<Decimal>| Fact {
            symbol: "X".into(),
            exchange: "NYSE".into(),
            asset_class: c.map(str::to_string),
            market_cap_usd: cap,
            shares_outstanding: None,
            cap_tier: cap.map(CapTier::of),
            sic_code: None,
            adv20: adv,
        };
        let s = summarize(&[
            f(Some("CS"), Some(dec!(1_000_000)), Some(dec!(5))),
            f(Some("CS"), None, None),
            f(Some("ETF"), None, Some(dec!(1))),
            f(None, None, None),
        ]);
        assert_eq!((s.rows, s.typed, s.with_cap, s.with_adv20), (4, 3, 1, 2));
        assert_eq!(s.by_class.get("CS"), Some(&2));
        assert_eq!(s.by_tier.get("nano"), Some(&1));
    }
}
