//! `universe-facts` (#226): nightly reference data for the scanner's universe.
//!
//! One row per symbol the scanner may scan (tradable on one of its major
//! exchanges, by Alpaca's list), with what free sources say about it (F-50
//! option B, DECISIONS 46; Massive until 2026-12):
//! - its security type (`CS`, `ETF`, `ADRC`, `UNIT`, ...), read from Nasdaq
//!   Trader's symbol directory;
//! - its market cap (the company's shares outstanding from SEC EDGAR times
//!   this line's close), that share count, and the SIC code from EDGAR;
//! - a cap tier derived from the cap;
//! - a 20-session average daily volume from Alpaca's daily bars.
//!
//! A fact a source does not give is `None` (NULL), never zero or a default.
//! A missing cap is not a nano-cap, and a fund with no cap is not unranked by
//! size. Where a cap cannot be sized honestly (an ADR, two share classes far
//! apart in price) it is absent rather than guessed; see [`build`].
//!
//! The type uses Massive's codes, so every consumer reads it unchanged. A
//! SPAC's units are `UNIT` and its SIC (6770, blank checks) says so twice; a
//! partnership's common units are its equity, `CS`. Which types a board shows
//! is the consumer's call (#229).
//!
//! This file is the pure core. `main.rs` makes the source calls, [`store`]
//! writes the Postgres table, and [`cache`] writes the Redis hash the scanner
//! reads.

pub mod cache;
pub mod store;

use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;
use common::session::UsSessionPhase;
use context_sources::edgar::CompanyTicker;
use context_sources::symdir;
use context_sources::{DailyBar, ListedAsset};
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
    /// The security type ([`context_sources::symdir::classify`]).
    pub asset_class: Option<String>,
    pub market_cap_usd: Option<Decimal>,
    /// The company's shares outstanding the cap was sized from (across
    /// classes when SEC states no per-class count); `None` when no cap was.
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

/// The fewest shares a listed common line can have: the exchanges' continued
/// listing floor (Nasdaq 500,000 publicly held, NYSE 600,000). A smaller
/// count is a filer's scaling slip (McDonald's 706.6 in SEC's 2026-Q3 frame
/// is millions), and multiplied by a price it would mint a false nano-cap.
pub const MIN_LISTED_SHARES: u64 = 500_000;

/// How far apart, as a ratio of highest to lowest close, a company's listed
/// common lines may trade for one company-wide share count to size each of
/// them: GOOGL and GOOG (within 1%) yes, BRK.A and BRK.B (1,500x) no.
pub const MAX_CLASS_PRICE_RATIO: Decimal = Decimal::from_parts(105, 0, 0, false, 2);

/// Every universe symbol's security type, from Nasdaq Trader's directory,
/// matched through [`symdir::key`]. A symbol the directory does not list
/// (or lists ambiguously) has none.
pub fn classes(
    universe: &[&ListedAsset],
    listings: &[symdir::Listing],
) -> HashMap<String, &'static str> {
    let index = symdir::index(listings);
    universe
        .iter()
        .filter_map(|a| {
            let l = index.get(&symdir::key(&a.symbol))?;
            Some((a.symbol.clone(), symdir::classify(&l.name, l.etf)))
        })
        .collect()
}

/// Every universe symbol's SEC filer, matched through [`symdir::key`]
/// (Alpaca's `BRK.B`, SEC's `BRK-B`). A key SEC gives two filers is no
/// match.
pub fn ciks(universe: &[&ListedAsset], tickers: &[CompanyTicker]) -> HashMap<String, u64> {
    let mut by_key: HashMap<String, Option<u64>> = HashMap::new();
    for t in tickers {
        by_key
            .entry(symdir::key(&t.ticker))
            .and_modify(|c| {
                if *c != Some(t.cik) {
                    *c = None;
                }
            })
            .or_insert(Some(t.cik));
    }
    universe
        .iter()
        .filter_map(|a| Some((a.symbol.clone(), (*by_key.get(&symdir::key(&a.symbol))?)?)))
        .collect()
}

/// The 20-session baseline and each symbol's newest close, from per-symbol
/// daily bars. The sessions are the newest [`ADV_SESSIONS`] any symbol
/// printed in, so a symbol that missed one of them has no baseline, as with
/// the whole-market grouped bars this replaces.
pub fn baseline(
    bars: &BTreeMap<String, Vec<DailyBar>>,
) -> (VolumeBaseline, HashMap<String, Decimal>) {
    let mut sessions: Vec<NaiveDate> = bars.values().flatten().map(|b| b.session).collect();
    sessions.sort_by(|a, b| b.cmp(a));
    sessions.dedup();
    sessions.truncate(ADV_SESSIONS);
    let mut per_session: BTreeMap<NaiveDate, Vec<DailyBar>> = BTreeMap::new();
    let mut closes = HashMap::new();
    for (symbol, list) in bars {
        for b in list {
            if sessions.contains(&b.session) {
                per_session.entry(b.session).or_default().push(b.clone());
            }
        }
        if let Some(newest) = list.iter().max_by_key(|b| b.session) {
            if sessions.contains(&newest.session) {
                closes.insert(symbol.clone(), newest.close);
            }
        }
    }
    let mut volume = VolumeBaseline::default();
    for (session, list) in &per_session {
        volume.add_session(*session, list);
    }
    (volume, closes)
}

/// What [`build`] joins, each keyed as its source keys it.
#[derive(Debug, Default)]
pub struct Sources<'a> {
    /// Universe symbol -> type ([`classes`]).
    pub classes: HashMap<String, &'a str>,
    /// Universe symbol -> SEC filer ([`ciks`]).
    pub ciks: HashMap<String, u64>,
    /// Filer -> shares outstanding, company-wide (cover page, else the
    /// weighted basic count).
    pub shares: HashMap<u64, u64>,
    /// Filer -> SIC code.
    pub sics: HashMap<u64, String>,
    /// Universe symbol -> newest close ([`baseline`]).
    pub closes: HashMap<String, Decimal>,
    pub volume: VolumeBaseline,
}

/// Join the universe to the sources, one [`Fact`] per symbol.
///
/// A market cap is the company's shares times this line's close, and only
/// for a common line (`CS`): a warrant, unit or preferred of the same filer
/// is not sized by the common's count, an ADR's ratio is unknown, and a fund
/// has no cap. A filer with several listed common lines is sized only when
/// they trade within [`MAX_CLASS_PRICE_RATIO`] of each other; otherwise the
/// count cannot be split between them and the cap is absent.
pub fn build(universe: &[&ListedAsset], src: &Sources) -> Vec<Fact> {
    let mut common_lines: HashMap<u64, Vec<&str>> = HashMap::new();
    for a in universe {
        if let (Some(&"CS"), Some(cik)) = (src.classes.get(&a.symbol), src.ciks.get(&a.symbol)) {
            common_lines
                .entry(*cik)
                .or_default()
                .push(a.symbol.as_str());
        }
    }
    let sized = |cik: u64| -> bool {
        let lines = &common_lines[&cik];
        if lines.len() == 1 {
            return true;
        }
        let px: Option<Vec<Decimal>> = lines.iter().map(|s| src.closes.get(*s).copied()).collect();
        let Some(px) = px else { return false };
        let (lo, hi) = px.iter().fold((Decimal::MAX, Decimal::MIN), |(lo, hi), p| {
            (lo.min(*p), hi.max(*p))
        });
        lo > Decimal::ZERO && hi / lo <= MAX_CLASS_PRICE_RATIO
    };
    universe
        .iter()
        .map(|a| {
            let class = src.classes.get(&a.symbol).copied();
            let cik = src.ciks.get(&a.symbol).copied();
            let shares = match (class, cik) {
                (Some("CS"), Some(cik)) => src
                    .shares
                    .get(&cik)
                    .copied()
                    .filter(|&n| n >= MIN_LISTED_SHARES && sized(cik)),
                _ => None,
            };
            let market_cap_usd = shares
                .zip(src.closes.get(&a.symbol))
                .filter(|(_, px)| **px > Decimal::ZERO)
                .map(|(n, px)| Decimal::from(n) * *px);
            Fact {
                symbol: a.symbol.clone(),
                exchange: a.exchange.clone(),
                asset_class: class.map(str::to_string),
                market_cap_usd,
                shares_outstanding: market_cap_usd.and(shares),
                cap_tier: market_cap_usd.map(CapTier::of),
                sic_code: cik.and_then(|c| src.sics.get(&c).cloned()),
                adv20: src.volume.adv20(&a.symbol),
            }
        })
        .collect()
}

/// What a run produced, for its log line.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub rows: usize,
    /// Rows the symbol directory typed.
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
            // Fractional volumes add up exactly.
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

    fn sources(rows: &[(&str, &'static str, Option<u64>, Option<Decimal>)]) -> Sources<'static> {
        let mut src = Sources::default();
        for (symbol, class, cik, close) in rows {
            src.classes.insert(symbol.to_string(), class);
            if let Some(c) = cik {
                src.ciks.insert(symbol.to_string(), *c);
            }
            if let Some(px) = close {
                src.closes.insert(symbol.to_string(), *px);
            }
        }
        src
    }

    #[test]
    fn a_sole_common_line_is_sized_by_the_companys_count() {
        let assets = vec![asset("AAPL", "NASDAQ", true)];
        let u = universe(&assets);
        let mut src = sources(&[("AAPL", "CS", Some(320_193), Some(dec!(277.5)))]);
        // The captured cover-page count and SIC (2026-12-08).
        src.shares.insert(320_193, 14_532_182_000);
        src.sics.insert(320_193, "3571".into());
        let f = &build(&u, &src)[0];
        assert_eq!(f.market_cap_usd, Some(dec!(4032680505000.0)));
        assert_eq!(f.cap_tier, Some(CapTier::Large));
        assert_eq!(f.shares_outstanding, Some(14_532_182_000));
        assert_eq!(f.sic_code.as_deref(), Some("3571"));
        assert_eq!(f.asset_class.as_deref(), Some("CS"));
        assert_eq!(f.adv20, None, "no sessions added");
    }

    #[test]
    fn classes_far_apart_in_price_are_not_sized_by_one_count() {
        let assets = vec![
            asset("BRK.A", "NYSE", true),
            asset("BRK.B", "NYSE", true),
            asset("GOOG", "NASDAQ", true),
            asset("GOOGL", "NASDAQ", true),
        ];
        let u = universe(&assets);
        let mut src = sources(&[
            ("BRK.A", "CS", Some(1_067_983), Some(dec!(720000))),
            ("BRK.B", "CS", Some(1_067_983), Some(dec!(480))),
            ("GOOG", "CS", Some(1_652_044), Some(dec!(301.2))),
            ("GOOGL", "CS", Some(1_652_044), Some(dec!(300.1))),
        ]);
        src.shares.insert(1_067_983, 1_440_000);
        src.shares.insert(1_652_044, 12_256_000_000);
        let f = build(&u, &src);
        assert_eq!(
            (f[0].market_cap_usd, f[1].market_cap_usd),
            (None, None),
            "BRK"
        );
        assert_eq!(f[2].market_cap_usd, Some(dec!(12256000000) * dec!(301.2)));
        assert_eq!(f[3].market_cap_usd, Some(dec!(12256000000) * dec!(300.1)));
    }

    #[test]
    fn only_a_common_line_is_sized() {
        let assets = vec![
            asset("CLBR", "NYSE", true),
            asset("CLBR.U", "NYSE", true),
            asset("CLBR.WS", "NYSE", true),
            asset("ZLAB", "NASDAQ", true),
            asset("SOXL", "ARCA", true),
        ];
        let u = universe(&assets);
        let mut src = sources(&[
            ("CLBR", "CS", Some(7), Some(dec!(10.2))),
            ("CLBR.U", "UNIT", Some(7), Some(dec!(10.5))),
            ("CLBR.WS", "WARRANT", Some(7), Some(dec!(0.4))),
            ("ZLAB", "ADRC", Some(9), Some(dec!(30))),
            ("SOXL", "ETF", None, Some(dec!(40))),
        ]);
        src.shares.insert(7, 25_000_000);
        src.shares.insert(9, 1_000_000_000);
        src.sics.insert(7, "6770".into());
        let f = build(&u, &src);
        assert_eq!(f[0].market_cap_usd, Some(dec!(255000000.0)), "the common");
        for x in &f[1..] {
            assert_eq!(
                (x.market_cap_usd, x.cap_tier, x.shares_outstanding),
                (None, None, None),
                "{}",
                x.symbol
            );
        }
        assert_eq!(
            f[1].sic_code.as_deref(),
            Some("6770"),
            "a unit keeps its filer's SIC"
        );
    }

    #[test]
    fn a_misscaled_count_mints_no_nano_cap() {
        let assets = vec![asset("MCD", "NYSE", true)];
        let u = universe(&assets);
        let mut src = sources(&[("MCD", "CS", Some(63_908), Some(dec!(300)))]);
        src.shares.insert(63_908, 707);
        assert_eq!(build(&u, &src)[0].market_cap_usd, None);
    }

    #[test]
    fn facts_absent_from_the_sources_are_absent_never_defaulted() {
        let assets = vec![asset("BAC.PRL", "NYSE", true)];
        let u = universe(&assets);
        let f = &build(&u, &Sources::default())[0];
        assert_eq!(f.exchange, "NYSE");
        assert_eq!(
            (
                &f.asset_class,
                f.market_cap_usd,
                f.cap_tier,
                &f.sic_code,
                f.adv20
            ),
            (&None, None, None, &None, None)
        );
    }

    #[test]
    fn a_ticker_two_filers_claim_matches_neither() {
        let assets = vec![asset("BRK.B", "NYSE", true), asset("DUP", "NYSE", true)];
        let u = universe(&assets);
        let t = |ticker: &str, cik| CompanyTicker {
            ticker: ticker.into(),
            cik,
            exchange: Some("NYSE".into()),
        };
        let got = ciks(&u, &[t("BRK-B", 1_067_983), t("DUP", 1), t("DUP", 2)]);
        assert_eq!(got.get("BRK.B"), Some(&1_067_983));
        assert_eq!(got.get("DUP"), None);
    }

    #[test]
    fn the_baseline_is_the_newest_twenty_sessions_any_symbol_printed_in() {
        let all = sessions(ADV_SESSIONS + 3);
        let mut bars = BTreeMap::new();
        bars.insert(
            "FULL".to_string(),
            all.iter()
                .map(|&s| bar("FULL", s, dec!(100)))
                .collect::<Vec<_>>(),
        );
        // Missed one of the newest twenty: no baseline, but its close stands.
        bars.insert(
            "GAP".to_string(),
            all.iter()
                .enumerate()
                .filter(|(i, _)| *i != 10)
                .map(|(_, &s)| bar("GAP", s, dec!(100)))
                .collect::<Vec<_>>(),
        );
        // Stopped printing before the window: no close either.
        bars.insert("OLD".to_string(), vec![bar("OLD", all[0], dec!(5))]);
        let (v, closes) = baseline(&bars);
        assert_eq!(v.sessions().len(), ADV_SESSIONS);
        assert_eq!(v.sessions()[0], *all.last().unwrap());
        assert_eq!(v.adv20("FULL"), Some(dec!(100)));
        assert_eq!(v.adv20("GAP"), None);
        assert_eq!(closes.get("GAP"), Some(&dec!(1)));
        assert_eq!(closes.get("OLD"), None);
    }

    #[test]
    fn the_directory_types_alpacas_spellings() {
        let assets = vec![asset("ABR.PRD", "NYSE", true), asset("NOPE", "NYSE", true)];
        let u = universe(&assets);
        let l = symdir::Listing {
            symbol: "ABR$D".into(),
            cqs_symbol: Some("ABRpD".into()),
            name: "Arbor Realty Trust 6.375% Series D Cumulative Redeemable Preferred Stock".into(),
            etf: false,
        };
        let c = classes(&u, &[l]);
        assert_eq!(c.get("ABR.PRD"), Some(&"PFD"));
        assert_eq!(c.get("NOPE"), None);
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
