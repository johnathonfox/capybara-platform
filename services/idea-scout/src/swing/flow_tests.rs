//! The swing funnel end to end (F-44 D slice 2), over a fake for every
//! source. Crate-internal so it can use the setups' synthetic series
//! (`setups::fixtures`) beside the captured corporate actions
//! (`context_sources::fixtures`).
//!
//! The market is built in code: 34 symbols on the session (Wednesday
//! 2026-10-21) and the one before, each named for what the funnel should do
//! with it. The stage-1 names sort in the order of the rules that drop them,
//! and the stage-2 names are given session dollar volumes in that order, so
//! the drops ledger must list them exactly in the design's order. The
//! grouped volume of a charted symbol is set to order the shortlist and is
//! independent of its daily bars' volumes (two sources, as live); its close
//! is its last bar's.
//!
//! The daily bars are the setups' synthetic series (built in code, not wire
//! frames), relabeled and re-dated to end on the session, plus a flat
//! benchmark. The corporate actions are the captured 2026-10-23 answers
//! (CTVA's spin-off, MSGS's announced one, DFAC's fund reorganization),
//! filtered by processing date to the window the funnel asks for.
//!
//! Every run that posts is held to the design's G1 on every candidate
//! ([`assert_g1`]) and to its ledger adding up ([`assert_ledger_adds_up`]).
//! The last test runs stage 1 over the captured whole market (Massive's
//! grouped bars for 2026-10-01) instead of the built one.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use chrono::{DateTime, Days, NaiveDate, TimeZone, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde_json::Value;

use context_sources::fixtures as fx;
use context_sources::{
    AssetListSource, CorporateAction, CorporateActionKind, CorporateActionsSource, DailyBar,
    EarningsEvent, EarningsSource, FailureKind, GroupedDailySource, ListedAsset,
    MultiDailyBarSource, NewsItem, NewsSource, QuoteFacts, ReportTime, Snapshot, SnapshotSource,
    SourceError, SourceResult, Vendor,
};
use contracts::idea_ops::{degraded, drop_reason as dr, funnel};

use super::names::{SetupFamily, SetupName};
use super::setups::{self, fixtures as sx, Choice, Limits};
use super::{indicators, run, run_with_ledger, score};
use crate::config::{Funnel, ScanConfig, SwingConfig, SwingHint, MAX_SWING_SHORTLIST};
use crate::core_api::CandidatesReq;
use crate::facts::{FactsError, UniverseFacts, UniverseFactsSource};
use crate::scan::{r6, ScanError};
use crate::universe::Drops;

// --- The market's named symbols ------------------------------------------

// Stage 1, the bar rules: the market is walked in symbol order, and these
// sort in the order of the rules that drop them.
const NOT_EQUITY: &str = "A-PD";
const HELD: &str = "BHELD";
const PENNY: &str = "CPENNY";
const NEW: &str = "DNEW";
const EXTENDED: &str = "EXTEND";
const THIN: &str = "FTHIN";
// Stage 1, the asset list.
const UNLISTED: &str = "GUNLISTED";
const HALTED: &str = "HHALTED";
// Stage 1, the universe facts.
const MICRO: &str = "IMICRO";
const PREFERRED: &str = "JPFD";
const SPAC: &str = "KSPAC";
// Stage 1, the shortlist: the least dollar volume of the survivors.
const CUT: &str = "LCUT";

// Stage 2, in shortlist order (session dollar volume, descending).
const NO_BARS: &str = "NOBARS";
const YOUNG: &str = "YOUNG";
const SLEEPY: &str = "SLEEPY";
const WILD: &str = "WILD";
const JUMP: &str = "JUMP";
const RUNNER: &str = "RUNNER";
const FRENZY: &str = "FRENZY";
const PINNED: &str = "PINNED";
/// CTVA's spin-off of VYLR, ex 2026-10-01: 20 days before the session.
const SPUN: &str = "CTVA";
/// MSGS's spin-off, ex 2026-10-27, listed ahead: 6 days after it.
const SPINNING: &str = "MSGS";
const NO_SHORT: &str = "NOSHORT";
const NOTHING: &str = "NOTHING";

// The admitted, and the walk.
/// A rally to resistance, shortable, and the most liquid of its family.
const RALLY: &str = "RALLY";
/// Trend pullbacks, by dollar volume: a wide regular-hours spread, an
/// earnings date tomorrow, no news, then DFAC (a fund reorganization in the
/// feed, which must not exclude it; a wide PREMARKET spread, which must not
/// either), then the family's third.
const WIDE: &str = "WIDE";
const REPORTS: &str = "REPORTS";
const QUIET: &str = "QUIET";
const REORGANIZED: &str = "DFAC";
const QUOTA: &str = "QUOTA";
/// A base break the asset list says is NOT shortable.
const BREAKS: &str = "BREAKS";
/// A base breakdown, shortable.
const DROPS: &str = "DROPS";
/// A climax reversal the asset list says nothing of shortability about, and
/// with no quote at all.
const FLUSH: &str = "FLUSH";
/// A climax top, shortable.
const SPIKE: &str = "SPIKE";

const BENCHMARK: &str = "SPY";

/// Every symbol named for a synthetic series: none may be in the captured
/// corporate-actions feed, or the scenario would test the feed, not them.
const SYNTHETIC: [&str; 20] = [
    NO_BARS, YOUNG, SLEEPY, WILD, JUMP, RUNNER, FRENZY, PINNED, NO_SHORT, NOTHING, RALLY, WIDE,
    REPORTS, QUIET, QUOTA, BREAKS, DROPS, FLUSH, SPIKE, CUT,
];

/// The ledger of the scenario's scan, exactly: every stage-1 and stage-2
/// drop in the design's order, then the walk's in rank order (all four are
/// pullbacks, so by dollar volume).
const LEDGER: [(&str, &str); 28] = [
    (NOT_EQUITY, dr::NOT_EQUITY_SYMBOL),
    (HELD, dr::HELD),
    (PENNY, dr::PRICE_BELOW_FLOOR),
    (NEW, dr::NO_PREVIOUS_CLOSE),
    (EXTENDED, dr::MOVE_TOO_EXTENDED),
    (THIN, dr::DOLLAR_VOLUME_BELOW_FLOOR),
    (UNLISTED, dr::NOT_TRADABLE_AT_BROKER),
    (HALTED, dr::NOT_TRADABLE_AT_BROKER),
    (MICRO, dr::CAP_TIER_EXCLUDED),
    (PREFERRED, dr::ASSET_CLASS_EXCLUDED),
    (SPAC, dr::BLANK_CHECK),
    (CUT, dr::BELOW_SHORTLIST),
    (NO_BARS, dr::BARS_UNAVAILABLE),
    (YOUNG, dr::INSUFFICIENT_HISTORY),
    (SLEEPY, dr::AVG_VOLUME_BELOW_FLOOR),
    (WILD, dr::TOO_VOLATILE),
    (JUMP, dr::MOVE_TOO_EXTENDED_ATR),
    (RUNNER, dr::RUN_TOO_EXTENDED),
    (FRENZY, dr::VOLUME_FRENZY),
    (PINNED, dr::PINNED_AFTER_GAP),
    (SPUN, dr::CORPORATE_ACTION),
    (SPINNING, dr::PENDING_CORPORATE_ACTION),
    (NO_SHORT, dr::SHORT_NOT_SHORTABLE),
    (NOTHING, dr::NO_SETUP),
    (WIDE, dr::SPREAD_TOO_WIDE),
    (REPORTS, dr::EARNINGS_BLACKOUT),
    (QUIET, dr::NO_RECENT_NEWS),
    (QUOTA, dr::SETUP_QUOTA_FULL),
];

/// The candidates, in rank order (score, descending), with their setups:
/// the breaks (≈ 79, the widest SMA spread and 20-session return), the
/// climaxes (≈ 76), then the pullback family, RALLY (≈ 66, the top
/// liquidity tier) over DFAC (≈ 62). Only the walk drops come between.
const POSTED: [(&str, SetupName); 6] = [
    (BREAKS, SetupName::BaseBreak),
    (DROPS, SetupName::BaseBreakdown),
    (SPIKE, SetupName::ClimaxTop),
    (FLUSH, SetupName::ClimaxReversal),
    (RALLY, SetupName::RallyToResistance),
    (REORGANIZED, SetupName::TrendPullback),
];

// --- Dates and times -----------------------------------------------------

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

/// Wednesday 2026-10-21, the session scanned.
fn session() -> NaiveDate {
    d(2026, 10, 21)
}

/// 17:00 New York on the session (EDT): the after-close scan.
fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 21, 21, 0, 0).unwrap()
}

/// 11:00 New York on the session: a regular-hours quote.
fn in_hours() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 21, 15, 0, 0).unwrap()
}

/// 08:30 New York the next morning: a premarket quote, as the 08:30 scan
/// sees it.
fn premarket() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 22, 12, 30, 0).unwrap()
}

// --- The daily-bar series (synthetic, built in code) ---------------------

/// `bars` as `symbol`'s, the last on the session, one calendar day apart.
fn labeled(symbol: &str, bars: Vec<DailyBar>) -> Vec<DailyBar> {
    let n = bars.len();
    bars.into_iter()
        .enumerate()
        .map(|(i, mut b)| {
            b.symbol = symbol.into();
            b.session = session() - Days::new((n - 1 - i) as u64);
            b
        })
        .collect()
}

/// 80 sessions closing at `close`, each `wick` either side of its body.
fn flat_at(close: Decimal, wick: Decimal) -> Vec<DailyBar> {
    sx::series(&[close; sx::BARS], wick, wick)
}

/// Only the last 54 sessions of a pullback: under the 55-bar floor.
fn young() -> Vec<DailyBar> {
    sx::pullback()[sx::BARS - 54..].to_vec()
}

/// A pullback trading half a million shares a day: under the 1M mean.
fn sleepy() -> Vec<DailyBar> {
    let mut bars = sx::pullback();
    for b in &mut bars {
        b.volume = sx::VOLUME / dec!(2);
    }
    bars
}

/// At 100 with a $12 range every session: ATR 12% of the price.
fn wild() -> Vec<DailyBar> {
    flat_at(dec!(100), dec!(6))
}

/// Flat at 100, ATR 1, then a 5-point close: 5 ATRs, though only 5%.
fn jump() -> Vec<DailyBar> {
    let mut closes = vec![dec!(100); sx::BARS - 1];
    closes.push(dec!(105));
    sx::series(&closes, dec!(0.5), dec!(0.5))
}

/// Flat at 60, then 2 a session for 20 sessions to 100: +67% in 20.
fn runner() -> Vec<DailyBar> {
    let closes: Vec<Decimal> = (0..sx::BARS)
        .map(|i| dec!(60) + dec!(2) * Decimal::from(i.saturating_sub(59)))
        .collect();
    sx::series(&closes, dec!(0.5), dec!(0.5))
}

/// Flat, and six times the volume today.
fn frenzy() -> Vec<DailyBar> {
    let mut bars = sx::flat();
    bars[sx::BARS - 1].volume = dec!(6) * sx::VOLUME;
    bars
}

/// An announced cash takeover: 60 sessions at $50 ($1 wide), a +20% close,
/// then 19 sessions pinned at $59.90 to $60.10, each $0.40 wide; 2M shares.
fn pinned() -> Vec<DailyBar> {
    let volume = dec!(2000000);
    let at = |i: usize, close: Decimal, range: Decimal| {
        sx::bar(
            i,
            close,
            close + range / dec!(2),
            close - range / dec!(2),
            close,
            volume,
        )
    };
    let pin = [dec!(59.9), dec!(60), dec!(60.1)];
    (0..sx::BARS)
        .map(|i| match i {
            0..=59 => at(i, dec!(50), dec!(1)),
            60 => at(i, dec!(60), dec!(0.6)),
            _ => at(i, pin[i % 3], dec!(0.4)),
        })
        .collect()
}

/// A benchmark that moved: 375 to bar 19, a ramp to 400 at bar 59, then to
/// 412 at bar 79. Its 20-session return is +3% exactly and its 60-session
/// one about +9.87%, so a return over the wrong window, or of the wrong
/// sign, shows.
fn benchmark_ramp() -> Vec<DailyBar> {
    let closes: Vec<Decimal> = (0..sx::BARS)
        .map(|i| match i {
            0..=19 => dec!(375),
            20..=59 => dec!(375) + dec!(0.625) * Decimal::from(i - 19),
            _ => dec!(400) + dec!(0.6) * Decimal::from(i - 59),
        })
        .collect();
    sx::series(&closes, dec!(1), dec!(1))
}

// --- The scenario ----------------------------------------------------------

fn upstream_down(vendor: Vendor) -> SourceError {
    SourceError {
        vendor,
        kind: FailureKind::Upstream,
        status: Some(503),
        message: "service unavailable".into(),
    }
}

/// Every source the swing funnel reads, faked, with what each was asked.
struct Scenario {
    today: Vec<DailyBar>,
    prev: Vec<DailyBar>,
    held: HashSet<String>,
    /// `None`: the asset list is down.
    assets: Option<Vec<ListedAsset>>,
    /// `None`: Redis is down.
    facts: Option<HashMap<String, UniverseFacts>>,
    /// The facts hash is missing (expired or never written): every field
    /// answers nil, which `RedisFacts` reads as `FactsError::Missing`.
    facts_missing: bool,
    /// `None`: the whole multi-symbol bars call fails.
    bars: Option<BTreeMap<String, Vec<DailyBar>>>,
    /// `None`: the corporate-actions endpoint is down.
    actions: Option<Vec<CorporateAction>>,
    quotes: HashMap<String, QuoteFacts>,
    /// `Some(n)`: every snapshots call from the `n`th (counted from 0)
    /// fails; `Some(0)`, the endpoint is down.
    snapshots_fail_from: Option<usize>,
    earnings: Vec<EarningsEvent>,
    /// The earnings calendar is down.
    earnings_down: bool,
    quiet: HashSet<String>,
    cfg: ScanConfig,
    asked: Mutex<Asked>,
}

#[derive(Debug, Default, Clone)]
struct Asked {
    grouped: Vec<NaiveDate>,
    assets: usize,
    facts: Vec<Vec<String>>,
    bars: Vec<(Vec<String>, u32, NaiveDate)>,
    actions: Vec<(NaiveDate, NaiveDate)>,
    snapshots: Vec<Vec<String>>,
    earnings: Vec<(NaiveDate, NaiveDate)>,
    news: Vec<String>,
}

fn scan_cfg() -> ScanConfig {
    ScanConfig {
        run_at_et: chrono::NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
        // More than the scenario can take, so the walk meets every admitted
        // symbol.
        top_n: 8,
        movers_top: 20,
        shortlist: 12,
        bars_lookback: 80,
        min_price: dec!(1),
        min_avg_volume_20d: dec!(500000),
        max_spread_bps: dec!(50),
        earnings_blackout_days: 2,
        earnings_lookahead_days: 14,
        news_days_back: 7,
        news_min_articles: 1,
        mover_bonus: dec!(1000),
        funnel: Funnel::Swing,
        swing: SwingConfig {
            // The 23 survivors of stage 1 less the one with the least
            // dollar volume.
            shortlist: 22,
            // Two of a family, so the pullbacks' third (QUOTA) drops for
            // the quota: the ledger and the posted six are this value's,
            // not the default's.
            max_per_setup: 2,
            ..SwingConfig::defaults()
        },
    }
}

/// Every captured corporate-actions answer: the named symbols', six weeks
/// of the market's, and the actions listed ahead.
fn feed() -> Vec<CorporateAction> {
    ["named", "market", "ahead"]
        .into_iter()
        .flat_map(fx::corporate_actions)
        .collect()
}

fn quote(bid: Decimal, ask: Decimal, at: DateTime<Utc>) -> QuoteFacts {
    QuoteFacts {
        bid,
        ask,
        bid_size: dec!(1),
        ask_size: dec!(1),
        at,
    }
}

fn listed(symbol: &str, tradable: bool, shortable: Option<bool>) -> ListedAsset {
    ListedAsset {
        symbol: symbol.into(),
        exchange: "NASDAQ".into(),
        tradable,
        name: Some(format!("{symbol} Holdings")),
        shortable,
        easy_to_borrow: shortable,
    }
}

fn facts(asset_class: &str, cap_tier: Option<&str>, sic: Option<&str>) -> UniverseFacts {
    UniverseFacts {
        as_of: d(2026, 10, 20),
        exchange: Some("XNAS".into()),
        asset_class: Some(asset_class.into()),
        market_cap_usd: cap_tier.map(|_| dec!(50000000000)),
        shares_outstanding: cap_tier.map(|_| 500_000_000),
        cap_tier: cap_tier.map(str::to_string),
        sic_code: sic.map(str::to_string),
        adv20: Some(dec!(1500000)),
    }
}

impl Scenario {
    fn new() -> Self {
        let mut sc = Scenario {
            today: Vec::new(),
            prev: Vec::new(),
            held: [HELD.to_string()].into(),
            assets: Some(Vec::new()),
            facts: Some(HashMap::new()),
            facts_missing: false,
            bars: Some(BTreeMap::new()),
            actions: Some(feed()),
            quotes: HashMap::new(),
            snapshots_fail_from: None,
            earnings: vec![
                earnings_on(REPORTS, d(2026, 10, 22)),
                earnings_on(REORGANIZED, d(2026, 10, 30)),
            ],
            earnings_down: false,
            quiet: [QUIET.to_string()].into(),
            cfg: scan_cfg(),
            asked: Mutex::new(Asked::default()),
        };

        // Stage 1: grouped rows only.
        sc.plain(NOT_EQUITY, dec!(25), dec!(1000000), Some(dec!(25)));
        sc.plain(HELD, dec!(50), dec!(1000000), Some(dec!(50)));
        sc.plain(PENNY, dec!(4.99), dec!(10000000), Some(dec!(4.99)));
        sc.plain(NEW, dec!(50), dec!(1000000), None);
        // +14%.
        sc.plain(EXTENDED, dec!(57), dec!(1000000), Some(dec!(50)));
        // $15M traded.
        sc.plain(THIN, dec!(50), dec!(300000), Some(dec!(50)));
        // $25M each: under CUT's $30M, should they ever reach the shortlist.
        for s in [UNLISTED, HALTED, MICRO, PREFERRED, SPAC] {
            sc.plain(s, dec!(25), dec!(1000000), Some(dec!(25)));
        }
        sc.plain(CUT, dec!(100), dec!(300000), Some(dec!(100)));

        // Stage 2's drops, by dollar volume (close x the grouped volume).
        sc.plain(NO_BARS, dec!(100), dec!(40000000), Some(dec!(100)));
        sc.charted(YOUNG, young(), dec!(40000000)); // 96.4 x 40M
        sc.charted(SLEEPY, sleepy(), dec!(39000000));
        sc.charted(WILD, wild(), dec!(37000000));
        sc.charted(JUMP, jump(), dec!(34000000)); // 105 x 34M
        sc.charted(RUNNER, runner(), dec!(35000000));
        sc.charted(FRENZY, frenzy(), dec!(34000000));
        sc.charted(PINNED, pinned(), dec!(55000000)); // 60 x 55M
        sc.charted(SPUN, sx::pullback(), dec!(33000000));
        sc.charted(SPINNING, sx::pullback(), dec!(32000000));
        sc.charted(NO_SHORT, sx::reflect(&sx::pullback()), dec!(29000000)); // 103.6
        sc.charted(NOTHING, sx::flat(), dec!(29000000));

        // The admitted. RALLY over $2B (the top liquidity tier); the
        // pullbacks in the $500M-$2B tier, by dollar volume in walk order.
        sc.charted(RALLY, sx::reflect(&sx::pullback()), dec!(20000000));
        sc.charted(WIDE, sx::pullback(), dec!(19000000));
        sc.charted(REPORTS, sx::pullback(), dec!(18000000));
        sc.charted(QUIET, sx::pullback(), dec!(17000000));
        sc.charted(REORGANIZED, sx::pullback(), dec!(16000000));
        sc.charted(QUOTA, sx::pullback(), dec!(15000000));
        sc.charted(BREAKS, sx::base(), dec!(10000000));
        sc.charted(DROPS, sx::reflect(&sx::base()), dec!(10000000));
        sc.charted(FLUSH, sx::climax(), dec!(10000000));
        sc.charted(SPIKE, sx::reflect(&sx::climax()), dec!(10000000));

        // The benchmark: flat, a 0% 20-session return. Fetched, never
        // scanned (not in the grouped rows).
        sc.bars.as_mut().unwrap().insert(
            BENCHMARK.into(),
            labeled(BENCHMARK, flat_at(dec!(400), dec!(1))),
        );

        // The asset list: everyone but UNLISTED, HALTED not tradable.
        let shortable = |s: &str| match s {
            NO_SHORT | BREAKS => Some(false),
            FLUSH => None,
            _ => Some(true),
        };
        let mut assets: Vec<ListedAsset> = sc
            .today
            .iter()
            .filter(|b| b.symbol != UNLISTED)
            .map(|b| listed(&b.symbol, b.symbol != HALTED, shortable(&b.symbol)))
            .collect();
        assets.push(listed(BENCHMARK, true, Some(true)));
        sc.assets = Some(assets);

        sc.facts = Some(HashMap::from([
            (MICRO.to_string(), facts("CS", Some("micro"), None)),
            (PREFERRED.to_string(), facts("PFD", None, None)),
            (SPAC.to_string(), facts("CS", Some("small"), Some("6770"))),
            (REORGANIZED.to_string(), facts("ETF", None, None)),
            (RALLY.to_string(), facts("CS", Some("large"), Some("3674"))),
        ]));

        // Quotes: 2 bps in regular hours for most; WIDE 200 bps in regular
        // hours; DFAC 200 bps premarket; FLUSH none.
        for b in &sc.today {
            sc.quotes.insert(
                b.symbol.clone(),
                quote(dec!(99.99), dec!(100.01), in_hours()),
            );
        }
        sc.quotes
            .insert(WIDE.into(), quote(dec!(99), dec!(101), in_hours()));
        sc.quotes
            .insert(REORGANIZED.into(), quote(dec!(99), dec!(101), premarket()));
        sc.quotes.remove(FLUSH);
        sc
    }

    /// A grouped row on the session (and, with `prev_close`, the session
    /// before) with no daily bars behind it.
    fn plain(
        &mut self,
        symbol: &str,
        close: Decimal,
        volume: Decimal,
        prev_close: Option<Decimal>,
    ) {
        self.today
            .push(grouped_row(symbol, session(), close, volume));
        if let Some(p) = prev_close {
            self.prev
                .push(grouped_row(symbol, d(2026, 10, 20), p, volume));
        }
    }

    /// `bars` as `symbol`'s daily bars, with its grouped rows from its last
    /// two closes and `volume` as the session's grouped volume.
    fn charted(&mut self, symbol: &str, bars: Vec<DailyBar>, volume: Decimal) {
        let bars = labeled(symbol, bars);
        let n = bars.len();
        self.plain(symbol, bars[n - 1].close, volume, Some(bars[n - 2].close));
        self.bars.as_mut().unwrap().insert(symbol.into(), bars);
    }

    async fn run(&self) -> Result<(CandidatesReq, Drops), ScanError> {
        run_with_ledger(
            session(),
            now(),
            &self.held,
            self,
            self,
            self,
            self,
            self,
            self,
            self,
            self,
            &self.cfg,
        )
        .await
    }

    /// The scan, which must post: G1's invariants hold on every candidate,
    /// and the counts are the ledger's.
    async fn posted(&self) -> (CandidatesReq, Drops) {
        let (req, drops) = self.run().await.expect("the scan posts");
        assert_g1(&req, &self.cfg);
        assert_ledger_adds_up(&req, &drops);
        (req, drops)
    }

    fn asked(&self) -> Asked {
        self.asked.lock().unwrap().clone()
    }

    /// The symbol's daily bars as served.
    fn bars_of(&self, symbol: &str) -> &[DailyBar] {
        &self.bars.as_ref().unwrap()[symbol]
    }

    fn row(&self, symbol: &str) -> &DailyBar {
        self.today.iter().find(|b| b.symbol == symbol).unwrap()
    }
}

fn grouped_row(symbol: &str, day: NaiveDate, close: Decimal, volume: Decimal) -> DailyBar {
    DailyBar {
        symbol: symbol.into(),
        session: day,
        open: close,
        high: close,
        low: close,
        close,
        volume,
        vwap: None,
        trades: None,
    }
}

fn earnings_on(symbol: &str, date: NaiveDate) -> EarningsEvent {
    EarningsEvent {
        symbol: symbol.into(),
        date,
        time: ReportTime::AfterClose,
        eps_estimate: None,
        revenue_estimate: None,
        fiscal_quarter: None,
        fiscal_year: None,
        eps_actual: None,
        revenue_actual: None,
    }
}

impl GroupedDailySource for Scenario {
    async fn grouped_daily(&self, day: NaiveDate) -> SourceResult<Vec<DailyBar>> {
        self.asked.lock().unwrap().grouped.push(day);
        Ok(if day == session() {
            self.today.clone()
        } else if day == d(2026, 10, 20) {
            self.prev.clone()
        } else {
            Vec::new()
        })
    }
}

impl AssetListSource for Scenario {
    async fn assets(&self) -> SourceResult<Vec<ListedAsset>> {
        self.asked.lock().unwrap().assets += 1;
        self.assets
            .clone()
            .ok_or_else(|| upstream_down(Vendor::Alpaca))
    }
}

impl UniverseFactsSource for Scenario {
    async fn universe_facts(
        &self,
        symbols: &[String],
    ) -> Result<HashMap<String, UniverseFacts>, FactsError> {
        self.asked.lock().unwrap().facts.push(symbols.to_vec());
        if self.facts_missing {
            return Err(FactsError::Missing {
                asked: symbols.len(),
            });
        }
        let Some(all) = &self.facts else {
            return Err(
                redis::RedisError::from((redis::ErrorKind::IoError, "connection refused")).into(),
            );
        };
        Ok(symbols
            .iter()
            .filter_map(|s| Some((s.clone(), all.get(s)?.clone())))
            .collect())
    }
}

impl MultiDailyBarSource for Scenario {
    async fn daily_bars_many(
        &self,
        symbols: &[String],
        limit: u32,
        until: NaiveDate,
    ) -> SourceResult<BTreeMap<String, Vec<DailyBar>>> {
        self.asked
            .lock()
            .unwrap()
            .bars
            .push((symbols.to_vec(), limit, until));
        let all = self
            .bars
            .as_ref()
            .ok_or_else(|| upstream_down(Vendor::Alpaca))?;
        Ok(symbols
            .iter()
            .filter_map(|s| Some((s.clone(), all.get(s)?.clone())))
            .collect())
    }
}

impl CorporateActionsSource for Scenario {
    async fn corporate_actions(
        &self,
        from: NaiveDate,
        to: NaiveDate,
    ) -> SourceResult<Vec<CorporateAction>> {
        self.asked.lock().unwrap().actions.push((from, to));
        let all = self
            .actions
            .as_ref()
            .ok_or_else(|| upstream_down(Vendor::Alpaca))?;
        // The endpoint selects by processing date.
        Ok(all
            .iter()
            .filter(|a| from <= a.process_date && a.process_date <= to)
            .cloned()
            .collect())
    }
}

impl SnapshotSource for Scenario {
    async fn snapshots(&self, symbols: &[String]) -> SourceResult<Vec<Snapshot>> {
        let calls = {
            let mut asked = self.asked.lock().unwrap();
            asked.snapshots.push(symbols.to_vec());
            asked.snapshots.len()
        };
        if self.snapshots_fail_from.is_some_and(|n| calls > n) {
            return Err(upstream_down(Vendor::Alpaca));
        }
        Ok(symbols
            .iter()
            .map(|s| Snapshot {
                symbol: s.clone(),
                last_trade: None,
                quote: self.quotes.get(s).cloned(),
                daily: None,
                prev_daily: None,
            })
            .collect())
    }
}

impl EarningsSource for Scenario {
    async fn earnings(&self, from: NaiveDate, to: NaiveDate) -> SourceResult<Vec<EarningsEvent>> {
        self.asked.lock().unwrap().earnings.push((from, to));
        if self.earnings_down {
            return Err(upstream_down(Vendor::Finnhub));
        }
        Ok(self.earnings.clone())
    }
}

impl NewsSource for Scenario {
    async fn news(
        &self,
        symbol: &str,
        _since: DateTime<Utc>,
        _limit: u32,
    ) -> SourceResult<Vec<NewsItem>> {
        self.asked.lock().unwrap().news.push(symbol.into());
        if self.quiet.contains(symbol) {
            return Ok(Vec::new());
        }
        Ok(vec![NewsItem {
            vendor: Vendor::Alpaca,
            publisher: None,
            headline: "x".into(),
            summary: None,
            url: None,
            published_at: now(),
            symbols: vec![symbol.into()],
            sentiment: None,
        }])
    }
}

// --- Checks every run must pass ------------------------------------------

fn dec_at(v: &Value, path: &[&str]) -> Decimal {
    let mut at = v;
    for key in path {
        at = &at[*key];
    }
    at.as_str()
        .unwrap_or_else(|| panic!("{path:?} is not a decimal string: {at}"))
        .parse()
        .unwrap()
}

/// The design's G1, on every candidate a run posts: no close under
/// `IDEA_SWING_MIN_PRICE`; a short hint only where the asset list said
/// shortable; every candidate a setup meeting the gate's limits (reward to
/// risk at least 1.5, the level within 5% of the close, the stop at least
/// 0.5 ATR away).
fn assert_g1(req: &CandidatesReq, cfg: &ScanConfig) {
    for c in &req.candidates {
        let f = &c.rank_facts;
        let price = dec_at(f, &["price"]);
        assert!(price >= cfg.swing.min_price, "{}: {price}", c.symbol);
        if c.direction_hint.as_deref() == Some("short") {
            assert_eq!(f["shortable"], true, "{}", c.symbol);
        }
        assert!(f["setup"]["name"].is_string(), "{}", c.symbol);
        let rr = dec_at(f, &["setup", "geometry_rr"]);
        assert!(rr >= dec!(1.5), "{}: rr {rr}", c.symbol);
        let level = dec_at(f, &["setup", "level"]);
        assert!(
            (level - price).abs() / price * dec!(100) <= dec!(5),
            "{}: level {level} vs {price}",
            c.symbol
        );
        let stop = dec_at(f, &["setup", "invalidation"]);
        let atr = dec_at(f, &["structure", "atr14"]);
        assert!(
            (price - stop).abs() >= dec!(0.5) * atr,
            "{}: stop {stop} vs {price}, ATR {atr}",
            c.symbol
        );
    }
}

/// The posted counts are the ledger's: its trace aggregated by reason,
/// plus the degraded markers, which name no symbol.
fn assert_ledger_adds_up(req: &CandidatesReq, drops: &Drops) {
    let mut expected: BTreeMap<String, i64> = BTreeMap::new();
    for (_, reason) in drops.trace() {
        assert!(!degraded::ALL.contains(reason), "{reason} named a symbol");
        *expected.entry(reason.to_string()).or_default() += 1;
    }
    for (key, n) in &req.dropped {
        if degraded::ALL.contains(&key.as_str()) {
            assert_eq!(*n, 1, "{key} counts once a scan");
            expected.insert(key.clone(), *n);
        }
    }
    assert_eq!(&expected, &req.dropped);
    assert_eq!(drops.counts(), &req.dropped);
}

fn symbols(req: &CandidatesReq) -> Vec<&str> {
    req.candidates.iter().map(|c| c.symbol.as_str()).collect()
}

fn candidate<'a>(req: &'a CandidatesReq, symbol: &str) -> &'a crate::core_api::CandidateOut {
    req.candidates
        .iter()
        .find(|c| c.symbol == symbol)
        .unwrap_or_else(|| panic!("{symbol} not posted: {:?}", symbols(req)))
}

fn markers(req: &CandidatesReq) -> Vec<&str> {
    req.dropped
        .keys()
        .map(String::as_str)
        .filter(|k| degraded::ALL.contains(k))
        .collect()
}

fn keys(v: &Value) -> Vec<&str> {
    let mut k: Vec<&str> = v
        .as_object()
        .unwrap_or_else(|| panic!("not an object: {v}"))
        .keys()
        .map(String::as_str)
        .collect();
    k.sort_unstable();
    k
}

/// What the score should be for `symbol`'s admitted setup, recomputed from
/// its bars with the design's inputs: the benchmark's 20-session return
/// (`None`: missing), its session dollar volume and the level knob.
fn expected_score(sc: &Scenario, symbol: &str, benchmark_ret20: Option<Decimal>) -> Decimal {
    let bars = sc.bars_of(symbol);
    let s = setups::structure(bars);
    let row = sc.row(symbol);
    let swing = &sc.cfg.swing;
    let limits = Limits {
        level_max_dist_pct: swing.level_max_dist_pct,
        min_geometry_rr: swing.min_geometry_rr,
        min_stop_atr: swing.min_stop_atr,
    };
    let choice = setups::choose(bars, &s, &swing.setups, Some(true), &limits, |a| {
        let rs = score::relative_strength_term(a.setup.direction(), s.ret20, benchmark_ret20);
        score::score(a, &s, rs, row.close * row.volume, swing.level_max_dist_pct)
    });
    let Choice::Admitted { score, .. } = choice else {
        panic!("{symbol}: {choice:?}");
    };
    r6(score)
}

// --- The tests -------------------------------------------------------------

#[tokio::test]
async fn every_rule_drops_its_named_symbol_in_the_designs_order() {
    let sc = Scenario::new();
    for a in sc.actions.as_ref().unwrap() {
        for s in SYNTHETIC {
            assert!(!a.symbols.iter().any(|x| x == s), "{s} is in the feed");
        }
    }
    let (req, drops) = sc.posted().await;

    let expected: Vec<(String, &str)> = LEDGER.iter().map(|(s, r)| (s.to_string(), *r)).collect();
    assert_eq!(drops.trace(), expected.as_slice());
    for (symbol, reason) in LEDGER {
        assert_eq!(drops.explain(symbol), [reason], "{symbol}");
    }
    // Every source answered: no marker.
    assert!(markers(&req).is_empty(), "{:?}", req.dropped);

    assert_eq!(req.scan_date, session());
    assert_eq!(req.universe, 34);
    // Ten admitted: RALLY, the five pullbacks, and the four of the other
    // two families.
    assert_eq!(req.ranked, 10);
    let posted: Vec<&str> = POSTED.iter().map(|(s, _)| *s).collect();
    assert_eq!(symbols(&req), posted);

    // One call per source, each asked what the design says.
    let asked = sc.asked();
    assert_eq!(asked.grouped, [session(), d(2026, 10, 20)]);
    assert_eq!(asked.assets, 1);
    // The facts are read once, for the symbols the bar and broker rules
    // kept, in symbol order.
    assert_eq!(asked.facts.len(), 1);
    let mut kept: Vec<String> = sc
        .today
        .iter()
        .map(|b| b.symbol.clone())
        .filter(|s| !LEDGER[..8].iter().any(|(x, _)| x == s))
        .collect();
    kept.sort();
    assert_eq!(asked.facts[0], kept);
    // The bars: one call, the 22 shortlisted by dollar volume and the
    // benchmark, IDEA_BARS_LOOKBACK of them to the session.
    assert_eq!(asked.bars.len(), 1);
    let (bar_symbols, limit, until) = &asked.bars[0];
    assert_eq!((*limit, *until), (80, session()));
    assert_eq!(bar_symbols.len(), 23);
    assert_eq!(bar_symbols.last().map(String::as_str), Some(BENCHMARK));
    assert_eq!(&bar_symbols[..2], [NO_BARS, YOUNG]);
    assert!(!bar_symbols.iter().any(|s| s == CUT));
    // The corporate actions: one call, the action-date window widened
    // (S - 30 - 7 to S + 20 + 30).
    assert_eq!(asked.actions, [(d(2026, 9, 14), d(2026, 12, 10))]);
    // The walk: one calendar call, one snapshots call for the ranked
    // (all ten: within top_n x 3), news for the five that reached it.
    assert_eq!(asked.earnings, [(session(), d(2026, 11, 4))]);
    assert_eq!(asked.snapshots.len(), 1);
    assert_eq!(asked.snapshots[0].len(), 10);
    assert_eq!(
        asked.snapshots[0][..5],
        [BREAKS, DROPS, SPIKE, FLUSH, RALLY]
    );
    assert_eq!(
        asked.news,
        [BREAKS, DROPS, SPIKE, FLUSH, RALLY, QUIET, REORGANIZED]
    );
}

#[tokio::test]
async fn the_admitted_candidates_carry_their_setups_and_rank_facts() {
    let sc = Scenario::new();
    let (req, _) = sc.posted().await;

    for (c, (symbol, setup)) in req.candidates.iter().zip(POSTED) {
        assert_eq!(c.symbol, symbol);
        let f = &c.rank_facts;
        assert_eq!(f["funnel"], funnel::SWING_V1, "{symbol}");
        assert_eq!(f["setup"]["name"], setup.as_str(), "{symbol}");
        let side = match setup.direction() {
            contracts::idea::Direction::Long => "long",
            contracts::idea::Direction::Short => "short",
        };
        assert_eq!(f["setup"]["direction"], side, "{symbol}");
        // The default hint is the setup's side.
        assert_eq!(c.direction_hint.as_deref(), Some(side), "{symbol}");
        // The rank score is the setup's score, recomputed from its bars with
        // the benchmark's 0% return.
        assert_eq!(c.rank_score, dec_at(f, &["setup", "score"]), "{symbol}");
        assert_eq!(
            c.rank_score,
            expected_score(&sc, symbol, Some(Decimal::ZERO)),
            "{symbol}"
        );

        assert_eq!(
            keys(f),
            [
                "change_pct",
                "corporate_actions",
                "dollar_volume",
                "easy_to_borrow",
                "exclusions_checked",
                "facts",
                "funnel",
                "legacy_composite",
                "next_earnings",
                "note",
                "price",
                "quote_at",
                "recent_news",
                "run_20d_pct",
                "setup",
                "setups_matched",
                "shortable",
                "spread_applied",
                "spread_bps",
                "structure",
                "volume",
            ],
            "{symbol}"
        );
        assert_eq!(
            keys(&f["setup"]),
            [
                "direction",
                "entry_zone",
                "evidence",
                "geometry_rr",
                "invalidation",
                "level",
                "level_kind",
                "name",
                "score",
                "target_ref",
            ]
        );
        assert_eq!(
            keys(&f["structure"]),
            [
                "atr14",
                "atr_pct",
                "h20",
                "l20",
                "ret20",
                "ret60",
                "rs20_vs_spy",
                "sma20",
                "sma50",
                "sma50_slope_10",
            ]
        );
        assert_eq!(
            f["exclusions_checked"],
            serde_json::json!({"asset_list": true, "universe_facts": true, "corporate_actions": true})
        );
        assert!(f["corporate_actions"].is_array(), "{symbol}");
        assert!(f["legacy_composite"].is_string(), "{symbol}");
        assert_eq!(f["setups_matched"], serde_json::json!([setup.as_str()]));
        assert_eq!(f["setup"]["entry_zone"].as_array().unwrap().len(), 2);
        assert!(!f["setup"]["evidence"].as_object().unwrap().is_empty());
        // The benchmark is flat, so relative strength is the own return.
        assert_eq!(f["structure"]["rs20_vs_spy"], f["structure"]["ret20"]);
        // Rank facts carry decimals as strings and no vendor text.
        assert!(f["price"].is_string() && f["dollar_volume"].is_string());
        assert!(!f.to_string().contains("Holdings"), "{symbol}");
        assert!(f["note"].as_str().unwrap().contains("not a forecast"));
    }
    let scores: Vec<Decimal> = req.candidates.iter().map(|c| c.rank_score).collect();
    assert!(scores.windows(2).all(|w| w[0] >= w[1]), "{scores:?}");

    // The facts as the hash had them, or null.
    let rally = &candidate(&req, RALLY).rank_facts;
    assert_eq!(
        rally["facts"],
        serde_json::json!({
            "asset_class": "CS",
            "cap_tier": "large",
            "market_cap_usd": "50000000000",
            "sic_code": "3674",
            "adv20": "1500000",
            "as_of": "2026-10-20",
        })
    );
    assert_eq!(rally["facts"].as_object().unwrap().len(), 6);
    assert_eq!(rally["shortable"], true);
    assert!(candidate(&req, SPIKE).rank_facts["facts"].is_null());
    assert_eq!(candidate(&req, FLUSH).rank_facts["shortable"], Value::Null);
    assert_eq!(candidate(&req, BREAKS).rank_facts["shortable"], false);

    // A fund reorganization does not exclude: DFAC's merger into itself is
    // in the window the funnel asked for, yet DFAC is posted, with no action
    // filed under it. CTVA's spin-off excludes it (the named and the market
    // answers both carry it: one action); MSGS's pending one does too.
    let window = sc.asked().actions[0];
    let feed = sc.actions.as_ref().unwrap();
    // The kinds of the distinct actions naming `s` in that window.
    let in_window = |s: &str| -> Vec<&str> {
        let by_id: BTreeMap<&str, &str> = feed
            .iter()
            .filter(|a| window.0 <= a.process_date && a.process_date <= window.1)
            .filter(|a| a.symbols.iter().any(|x| x == s))
            .map(|a| (a.id.as_str(), a.kind.as_str()))
            .collect();
        by_id.into_values().collect()
    };
    assert_eq!(in_window(REORGANIZED), ["stock_merger"]);
    assert!(feed
        .iter()
        .any(|a| a.symbols == [REORGANIZED] && a.acquirer.as_deref() == Some(REORGANIZED)));
    assert_eq!(in_window(SPUN), ["spin_off"]);
    assert_eq!(in_window(SPINNING), ["spin_off"]);
    let dfac = &candidate(&req, REORGANIZED).rank_facts;
    assert_eq!(dfac["corporate_actions"], serde_json::json!([]));
    assert_eq!(dfac["facts"]["asset_class"], "ETF");
    assert_eq!(dfac["next_earnings"], "2026-10-30");
    assert_eq!(dfac["recent_news"], 1);
}

#[tokio::test]
async fn the_family_quota_holds_and_the_spread_applies_only_in_regular_hours() {
    let sc = Scenario::new();
    let (req, drops) = sc.posted().await;

    // Two of the pullback family are taken (RALLY's short and DFAC's long);
    // the three dropped on the way did not count; the third taken would be
    // QUOTA's, which drops without a vendor call.
    let family = |c: &crate::core_api::CandidateOut| {
        SetupName::parse(c.rank_facts["setup"]["name"].as_str().unwrap())
            .unwrap()
            .family()
    };
    for f in [
        SetupFamily::TrendPullback,
        SetupFamily::BaseBreak,
        SetupFamily::ClimaxReversal,
    ] {
        assert_eq!(req.candidates.iter().filter(|c| family(c) == f).count(), 2);
    }
    assert_eq!(drops.explain(QUOTA), [dr::SETUP_QUOTA_FULL]);
    assert!(!sc.asked().news.iter().any(|s| s == QUOTA));

    // WIDE's 200 bps were quoted in regular hours: dropped. DFAC's 200 bps
    // premarket: recorded, not applied.
    assert_eq!(drops.explain(WIDE), [dr::SPREAD_TOO_WIDE]);
    let dfac = &candidate(&req, REORGANIZED).rank_facts;
    assert_eq!(dfac["spread_applied"], false);
    assert_eq!(dfac["spread_bps"], "200");
    assert_eq!(dfac["quote_at"], serde_json::json!(premarket()));
    // A regular-hours quote under the cap: applied and kept.
    let rally = &candidate(&req, RALLY).rank_facts;
    assert_eq!(rally["spread_applied"], true);
    assert_eq!(rally["spread_bps"], "2");
    assert_eq!(rally["quote_at"], serde_json::json!(in_hours()));
    // No quote at all: nothing to apply.
    let flush = &candidate(&req, FLUSH).rank_facts;
    assert_eq!(flush["spread_applied"], false);
    assert!(flush["spread_bps"].is_null() && flush["quote_at"].is_null());

    // The same scan with one more allowed per family takes QUOTA too.
    let mut roomy = Scenario::new();
    roomy.cfg.swing.max_per_setup = 3;
    let (req, drops) = roomy.posted().await;
    assert!(symbols(&req).contains(&QUOTA));
    assert_eq!(drops.count(dr::SETUP_QUOTA_FULL), 0);
}

/// The family quota and the walk's own drops can carry the walk past the
/// first snapshots window, the first `top_n x 3` picks. The first pick past
/// it asks for the next window, so a wide regular-hours spread there drops
/// as it would inside the first.
#[tokio::test]
async fn a_pick_past_the_first_snapshots_window_is_spread_checked() {
    let past_the_window = || {
        let mut sc = Scenario::new();
        // A window of 6, BREAKS to WIDE. BREAKS is taken and fills its
        // family, so DROPS drops for the quota; the climaxes and RALLY have
        // no news; WIDE's spread is too wide.
        sc.cfg.top_n = 2;
        sc.cfg.swing.max_per_setup = 1;
        sc.quiet.extend([SPIKE, FLUSH, RALLY].map(String::from));
        // DFAC, past the window: 200 bps quoted in regular hours.
        sc.quotes
            .insert(REORGANIZED.into(), quote(dec!(99), dec!(101), in_hours()));
        sc
    };

    let sc = past_the_window();
    let (req, drops) = sc.posted().await;
    assert_eq!(drops.explain(REORGANIZED), [dr::SPREAD_TOO_WIDE]);
    assert_eq!(drops.explain(WIDE), [dr::SPREAD_TOO_WIDE]);
    assert_eq!(drops.explain(DROPS), [dr::SETUP_QUOTA_FULL]);
    assert_eq!(symbols(&req), [BREAKS, QUOTA]);
    assert!(markers(&req).is_empty(), "{:?}", req.dropped);
    // The next window starts at REPORTS, the first pick past the first, and
    // holds the picks from it on whose family is not full: the pullbacks.
    assert_eq!(
        sc.asked().snapshots,
        [
            vec![BREAKS, DROPS, SPIKE, FLUSH, RALLY, WIDE],
            vec![REPORTS, QUIET, REORGANIZED, QUOTA]
        ]
    );
    // QUOTA, also past the first window, was spread-checked too.
    let quota = &candidate(&req, QUOTA).rank_facts;
    assert_eq!(quota["spread_applied"], true);
    assert_eq!(quota["spread_bps"], "2");
    assert_eq!(quota["quote_at"], serde_json::json!(in_hours()));

    // A later window's call failing fails open, and stops the calls: with a
    // window of 3 and only DFAC with news, the walk passes the first window
    // (BREAKS to SPIKE, quoted), asks for FLUSH to WIDE (fails), and asks
    // nothing more from REPORTS on. The marker counts once; DFAC, which no
    // call answered, posts with its 200 bps unseen.
    let mut sc = past_the_window();
    sc.cfg.top_n = 1;
    sc.cfg.swing.max_per_setup = 2;
    sc.quiet
        .extend([BREAKS, DROPS, SPIKE, FLUSH, RALLY, WIDE].map(String::from));
    sc.snapshots_fail_from = Some(1);
    let (req, drops) = sc.posted().await;
    assert_eq!(markers(&req), [degraded::SNAPSHOTS_UNAVAILABLE]);
    assert_eq!(symbols(&req), [REORGANIZED]);
    assert_eq!(drops.explain(WIDE), [dr::NO_RECENT_NEWS]);
    assert_eq!(drops.explain(REPORTS), [dr::EARNINGS_BLACKOUT]);
    let dfac = &candidate(&req, REORGANIZED).rank_facts;
    assert_eq!(dfac["spread_applied"], false);
    assert!(dfac["spread_bps"].is_null() && dfac["quote_at"].is_null());
    assert_eq!(
        sc.asked().snapshots,
        [vec![BREAKS, DROPS, SPIKE], vec![FLUSH, RALLY, WIDE]]
    );
}

/// One posted candidate's rank facts are its own numbers, each derived here
/// from its fixture by hand: DFAC, a pullback (`sx::pullback`) on 16M
/// shares. And a corporate action in the window the funnel asked for that
/// the rule does not count is recorded under its symbol, in the entry's
/// shape, a takeover with its acquirer.
#[tokio::test]
async fn the_rank_facts_are_the_candidates_own_numbers() {
    let mut sc = Scenario::new();
    // BREAKS: a takeover 36 days and a split 35 days before the session
    // (the rule looks back 30), and a spin-off 25 days after it (the rule
    // looks ahead 20), all processed inside the query window.
    let action = |id: &str, kind, date, process_date| CorporateAction {
        id: id.into(),
        kind,
        date,
        process_date,
        symbols: vec![BREAKS.into()],
        acquirer: None,
        rates: None,
    };
    sc.actions.as_mut().unwrap().extend([
        action(
            "test-spin",
            CorporateActionKind::SpinOff,
            d(2026, 11, 15),
            d(2026, 11, 14),
        ),
        action(
            "test-split",
            CorporateActionKind::ForwardSplit,
            d(2026, 9, 16),
            d(2026, 9, 17),
        ),
        CorporateAction {
            acquirer: Some("BUYR".into()),
            ..action(
                "test-takeover",
                CorporateActionKind::CashMerger,
                d(2026, 9, 15),
                d(2026, 9, 15),
            )
        },
    ]);
    let (req, _) = sc.posted().await;

    let bars = sc.bars_of(REORGANIZED);
    let n = bars.len();
    let last = |k: usize| &bars[n - k..];
    let mean = |w: &[DailyBar]| w.iter().map(|b| b.close).sum::<Decimal>() / Decimal::from(w.len());
    // Wilder's ATR(14), written out: the mean of the first 14 true ranges,
    // then (atr x 13 + tr) / 14.
    let tr: Vec<Decimal> = bars
        .windows(2)
        .map(|w| {
            let (h, l, pc) = (w[1].high, w[1].low, w[0].close);
            (h - l).max((h - pc).abs()).max((l - pc).abs())
        })
        .collect();
    let mut atr = tr[..14].iter().copied().sum::<Decimal>() / dec!(14);
    for t in &tr[14..] {
        atr = (atr * dec!(13) + t) / dec!(14);
    }
    let close = bars[n - 1].close;
    let prev_close = bars[n - 2].close;
    let sma20 = mean(last(20));
    let sma50 = mean(last(50));
    let h20 = last(20).iter().map(|b| b.high).max().unwrap();
    let l20 = last(20).iter().map(|b| b.low).min().unwrap();
    // The fixture's documented numbers.
    assert_eq!(
        (close, sma20, sma50, h20, l20),
        (dec!(96.4), dec!(96.725), dec!(95.36), dec!(106), dec!(94.9))
    );
    assert_eq!(atr.round_dp(4), dec!(2.4243));

    let f = &candidate(&req, REORGANIZED).rank_facts;
    assert_eq!(dec_at(f, &["price"]), close);
    assert_eq!(dec_at(f, &["volume"]), dec!(16000000));
    assert_eq!(dec_at(f, &["dollar_volume"]), close * dec!(16000000));
    assert_eq!(dec_at(f, &["dollar_volume"]), dec!(1542400000));
    assert_eq!(
        dec_at(f, &["change_pct"]),
        r6((close / prev_close - Decimal::ONE) * dec!(100))
    );
    let structure = |k: &str| dec_at(f, &["structure", k]);
    assert_eq!(structure("sma20"), sma20);
    assert_eq!(structure("sma50"), sma50);
    assert_eq!(structure("h20"), h20);
    assert_eq!(structure("l20"), l20);
    assert_eq!(structure("atr14"), r6(atr));
    assert_eq!(structure("atr_pct"), r6(atr / close * dec!(100)));

    // BREAKS: no action is counted, so it is posted, and all three are
    // recorded, by date, each as `{kind, date, process_date, symbols,
    // acquirer}`; the acquirer is null but for the takeover.
    let breaks = &candidate(&req, BREAKS).rank_facts;
    assert_eq!(
        breaks["corporate_actions"],
        serde_json::json!([
            {
                "kind": "cash_merger",
                "date": "2026-09-15",
                "process_date": "2026-09-15",
                "symbols": [BREAKS],
                "acquirer": "BUYR",
            },
            {
                "kind": "forward_split",
                "date": "2026-09-16",
                "process_date": "2026-09-17",
                "symbols": [BREAKS],
                "acquirer": null,
            },
            {
                "kind": "spin_off",
                "date": "2026-11-15",
                "process_date": "2026-11-14",
                "symbols": [BREAKS],
                "acquirer": null,
            },
        ])
    );
}

/// A benchmark that moved: relative strength is the symbol's 20-session
/// return less the benchmark's 20-session return (+3%, not its 60-session
/// +9.87%), and the posted score is the one recomputed with it.
#[tokio::test]
async fn relative_strength_is_against_the_benchmarks_20_session_return() {
    let mut sc = Scenario::new();
    let ramp = labeled(BENCHMARK, benchmark_ramp());
    let bench20 = dec!(3);
    assert_eq!(
        indicators::ret_pct(&ramp, setups::RET_SHORT_BARS),
        Some(bench20)
    );
    let bench60 = indicators::ret_pct(&ramp, setups::RET_LONG_BARS).unwrap();
    assert!(dec!(9.86) < bench60 && bench60 < dec!(9.87), "{bench60}");
    sc.bars.as_mut().unwrap().insert(BENCHMARK.into(), ramp);
    let (req, _) = sc.posted().await;
    assert!(markers(&req).is_empty(), "{:?}", req.dropped);
    assert_eq!(req.candidates.len(), POSTED.len());
    for c in &req.candidates {
        let f = &c.rank_facts;
        let own = setups::structure(sc.bars_of(&c.symbol)).ret20.unwrap();
        assert_eq!(dec_at(f, &["structure", "ret20"]), r6(own), "{}", c.symbol);
        assert_eq!(
            dec_at(f, &["structure", "rs20_vs_spy"]),
            r6(own - bench20),
            "{}",
            c.symbol
        );
        assert_eq!(
            c.rank_score,
            expected_score(&sc, &c.symbol, Some(bench20)),
            "{}",
            c.symbol
        );
        // The benchmark's return moved this score.
        assert_ne!(
            c.rank_score,
            expected_score(&sc, &c.symbol, Some(Decimal::ZERO)),
            "{}",
            c.symbol
        );
    }
}

/// The snapshots and the earnings calendar each fail open: its marker
/// counted once, candidates still posted, and the check it feeds skipped
/// and recorded as null.
#[tokio::test]
async fn the_snapshots_and_the_calendar_down_fail_open_with_their_markers() {
    // Snapshots down: no quote, so no spread is checked; WIDE's 200 bps go
    // unseen and it is the pullback family's second.
    let mut sc = Scenario::new();
    sc.snapshots_fail_from = Some(0);
    let (req, drops) = sc.posted().await;
    assert_eq!(markers(&req), [degraded::SNAPSHOTS_UNAVAILABLE]);
    assert_eq!(req.dropped[degraded::SNAPSHOTS_UNAVAILABLE], 1);
    assert_eq!(drops.count(dr::SPREAD_TOO_WIDE), 0);
    assert_eq!(symbols(&req), [BREAKS, DROPS, SPIKE, FLUSH, RALLY, WIDE]);
    for c in &req.candidates {
        let f = &c.rank_facts;
        assert_eq!(f["spread_applied"], false, "{}", c.symbol);
        assert!(f["spread_bps"].is_null(), "{}", c.symbol);
        assert!(f["quote_at"].is_null(), "{}", c.symbol);
    }
    // One call, which failed; the calendar still answered.
    assert_eq!(sc.asked().snapshots.len(), 1);
    assert_eq!(drops.explain(REPORTS), [dr::SETUP_QUOTA_FULL]);

    // The calendar down: no blackout; REPORTS, reporting tomorrow, is the
    // pullback family's second, and no candidate has a next earnings date.
    let mut sc = Scenario::new();
    sc.earnings_down = true;
    let (req, drops) = sc.posted().await;
    assert_eq!(markers(&req), [degraded::EARNINGS_CALENDAR_UNAVAILABLE]);
    assert_eq!(req.dropped[degraded::EARNINGS_CALENDAR_UNAVAILABLE], 1);
    assert_eq!(drops.count(dr::EARNINGS_BLACKOUT), 0);
    assert_eq!(symbols(&req), [BREAKS, DROPS, SPIKE, FLUSH, RALLY, REPORTS]);
    for c in &req.candidates {
        assert!(c.rank_facts["next_earnings"].is_null(), "{}", c.symbol);
    }
    // The spread still applied.
    assert_eq!(drops.explain(WIDE), [dr::SPREAD_TOO_WIDE]);
    assert_eq!(sc.asked().earnings.len(), 1);

    // Both down: each marker once.
    let mut sc = Scenario::new();
    sc.snapshots_fail_from = Some(0);
    sc.earnings_down = true;
    let (req, _) = sc.posted().await;
    assert_eq!(
        markers(&req),
        [
            degraded::EARNINGS_CALENDAR_UNAVAILABLE,
            degraded::SNAPSHOTS_UNAVAILABLE
        ]
    );
    assert!(!req.candidates.is_empty());
    for c in &req.candidates {
        let f = &c.rank_facts;
        assert_eq!(f["spread_applied"], false, "{}", c.symbol);
        assert!(f["spread_bps"].is_null() && f["quote_at"].is_null());
        assert!(f["next_earnings"].is_null(), "{}", c.symbol);
    }
}

#[tokio::test]
async fn the_hint_follows_idea_swing_hint() {
    let hints = |req: &CandidatesReq| -> Vec<(String, Option<String>)> {
        req.candidates
            .iter()
            .map(|c| (c.symbol.clone(), c.direction_hint.clone()))
            .collect()
    };
    let owned = |pairs: &[(&str, Option<&str>)]| -> Vec<(String, Option<String>)> {
        pairs
            .iter()
            .map(|(s, h)| (s.to_string(), h.map(str::to_string)))
            .collect()
    };

    let sc = Scenario::new();
    let (req, _) = sc.posted().await;
    assert_eq!(
        hints(&req),
        owned(&[
            (BREAKS, Some("long")),
            (DROPS, Some("short")),
            (SPIKE, Some("short")),
            (FLUSH, Some("long")),
            (RALLY, Some("short")),
            (REORGANIZED, Some("long")),
        ])
    );

    // Structural: long only where the asset list says not shortable
    // (BREAKS); unknown (FLUSH) and shortable get none.
    let mut sc = Scenario::new();
    sc.cfg.swing.hint = SwingHint::Structural;
    let (structural, _) = sc.posted().await;
    assert_eq!(
        hints(&structural),
        owned(&[
            (BREAKS, Some("long")),
            (DROPS, None),
            (SPIKE, None),
            (FLUSH, None),
            (RALLY, None),
            (REORGANIZED, None),
        ])
    );

    let mut sc = Scenario::new();
    sc.cfg.swing.hint = SwingHint::Off;
    let (off, _) = sc.posted().await;
    assert!(off.candidates.iter().all(|c| c.direction_hint.is_none()));

    // The hint changes nothing else.
    let strip = |req: &CandidatesReq| -> Vec<(String, Decimal, Value)> {
        req.candidates
            .iter()
            .map(|c| (c.symbol.clone(), c.rank_score, c.rank_facts.clone()))
            .collect()
    };
    assert_eq!(strip(&req), strip(&structural));
    assert_eq!(strip(&req), strip(&off));
}

#[tokio::test]
async fn the_gate_limits_are_the_configured_ones() {
    // Tightened so each family fails a different limit: the climaxes'
    // levels are about 1% away (the pullbacks' and breaks' 0.3%), the
    // breaks' reward to risk is about 2.98 (the pullbacks' 5.8), and the
    // pullbacks' stops are about 0.68 ATR away.
    let mut sc = Scenario::new();
    sc.cfg.swing.level_max_dist_pct = dec!(0.5);
    sc.cfg.swing.min_geometry_rr = dec!(3.5);
    sc.cfg.swing.min_stop_atr = dec!(0.8);
    let (req, drops) = sc.run().await.unwrap();
    assert_ledger_adds_up(&req, &drops);
    for (symbol, reason) in [
        (FLUSH, dr::LEVEL_TOO_FAR),
        (SPIKE, dr::LEVEL_TOO_FAR),
        (BREAKS, dr::GEOMETRY_RR_BELOW_FLOOR),
        (DROPS, dr::GEOMETRY_RR_BELOW_FLOOR),
        (REORGANIZED, dr::STOP_TOO_TIGHT),
        (RALLY, dr::STOP_TOO_TIGHT),
    ] {
        assert_eq!(drops.explain(symbol), [reason], "{symbol}");
    }
    assert!(req.candidates.is_empty());
    assert_eq!(req.ranked, 0);
}

/// The asset list failed, or answered with no assets at all (which no real
/// day does): either way it did not answer, so the marker is recorded, no
/// symbol drops for tradability, and no short is admitted.
#[tokio::test]
async fn the_asset_list_down_admits_no_short_and_drops_nothing_for_tradability() {
    for empty in [false, true] {
        let mut sc = Scenario::new();
        sc.assets = if empty { Some(Vec::new()) } else { None };
        the_asset_list_did_not_answer(sc, empty).await;
    }
}

async fn the_asset_list_did_not_answer(sc: Scenario, empty: bool) {
    let (req, drops) = sc.posted().await;
    assert_eq!(
        markers(&req),
        [degraded::ASSET_LIST_UNAVAILABLE],
        "empty={empty}"
    );
    assert_eq!(drops.count(dr::NOT_TRADABLE_AT_BROKER), 0);
    // UNLISTED and HALTED now reach the shortlist, and their $25M is cut.
    assert_eq!(drops.explain(UNLISTED), [dr::BELOW_SHORTLIST]);
    assert_eq!(drops.explain(HALTED), [dr::BELOW_SHORTLIST]);
    // Shortability unknown: every short setup is discarded.
    for s in [RALLY, SPIKE, DROPS, NO_SHORT] {
        assert_eq!(drops.explain(s), [dr::SHORT_NOT_SHORTABLE], "{s}");
    }
    assert!(!req.candidates.is_empty());
    for c in &req.candidates {
        assert_eq!(c.direction_hint.as_deref(), Some("long"), "{}", c.symbol);
        assert_eq!(c.rank_facts["setup"]["direction"], "long");
        assert!(c.rank_facts["shortable"].is_null());
        assert!(c.rank_facts["easy_to_borrow"].is_null());
        assert_eq!(c.rank_facts["exclusions_checked"]["asset_list"], false);
    }
}

/// Redis down, or the hash missing (expired past its TTL, or never
/// written): either way the facts did not answer, so the marker is
/// recorded, the facts rules are skipped, and no candidate claims they were
/// checked.
#[tokio::test]
async fn the_facts_down_skip_their_rules_and_record_null() {
    for missing in [false, true] {
        let mut sc = Scenario::new();
        if missing {
            sc.facts_missing = true;
        } else {
            sc.facts = None;
        }
        let (req, drops) = sc.posted().await;
        assert_eq!(
            markers(&req),
            [degraded::UNIVERSE_FACTS_UNAVAILABLE],
            "missing={missing}"
        );
        for reason in [
            dr::CAP_TIER_EXCLUDED,
            dr::ASSET_CLASS_EXCLUDED,
            dr::BLANK_CHECK,
        ] {
            assert_eq!(drops.count(reason), 0, "{reason}");
        }
        for s in [MICRO, PREFERRED, SPAC] {
            assert_eq!(drops.explain(s), [dr::BELOW_SHORTLIST], "{s}");
        }
        assert_eq!(sc.asked().facts.len(), 1);
        for c in &req.candidates {
            assert!(c.rank_facts["facts"].is_null(), "{}", c.symbol);
            assert_eq!(c.rank_facts["exclusions_checked"]["universe_facts"], false);
        }
        assert_eq!(symbols(&req), POSTED.map(|(s, _)| s));
    }
}

#[tokio::test]
async fn the_corporate_actions_down_skip_the_rule_and_record_null() {
    let mut sc = Scenario::new();
    sc.actions = None;
    let (req, drops) = sc.posted().await;
    assert_eq!(markers(&req), [degraded::CORPORATE_ACTIONS_UNAVAILABLE]);
    assert_eq!(drops.count(dr::CORPORATE_ACTION), 0);
    assert_eq!(drops.count(dr::PENDING_CORPORATE_ACTION), 0);
    // The bar rules still ran.
    assert_eq!(drops.explain(PINNED), [dr::PINNED_AFTER_GAP]);
    // CTVA and MSGS are pullbacks like any other now: admitted.
    assert_eq!(req.ranked, 12);
    for s in [SPUN, SPINNING] {
        assert!(
            drops.explain(s).is_empty() || drops.explain(s) == [dr::SETUP_QUOTA_FULL],
            "{s}: {:?}",
            drops.explain(s)
        );
    }
    for c in &req.candidates {
        assert!(c.rank_facts["corporate_actions"].is_null(), "{}", c.symbol);
        assert_eq!(
            c.rank_facts["exclusions_checked"]["corporate_actions"],
            false
        );
    }
}

#[tokio::test]
async fn the_benchmark_missing_makes_relative_strength_neutral() {
    let mut sc = Scenario::new();
    sc.bars.as_mut().unwrap().remove(BENCHMARK);
    let (req, _) = sc.posted().await;
    assert_eq!(markers(&req), [degraded::BENCHMARK_UNAVAILABLE]);
    assert!(!req.candidates.is_empty());
    for c in &req.candidates {
        // Every relative-strength term is 0.5: the score recomputed with no
        // benchmark return is the posted one.
        assert_eq!(
            c.rank_score,
            expected_score(&sc, &c.symbol, None),
            "{}",
            c.symbol
        );
        assert!(c.rank_facts["structure"]["rs20_vs_spy"].is_null());
        assert!(c.rank_facts["structure"]["ret20"].is_string());
    }
    // And it differs from the benchmarked score where the own return is not
    // the benchmark's.
    let normal = Scenario::new();
    assert_ne!(
        expected_score(&normal, RALLY, Some(Decimal::ZERO)),
        expected_score(&normal, RALLY, None)
    );
}

/// A symbol whose served bars stop the day before the session (halted on
/// it, or the vendor late with its newest bar) drops as `bars_unavailable`
/// before any bar rule: its setup would be judged from a close the
/// candidate does not post.
#[tokio::test]
async fn bars_that_end_before_the_session_are_unavailable() {
    let mut sc = Scenario::new();
    // RALLY's 80 bars, each re-dated a day earlier: the same pattern, which
    // would still be admitted and posted, ending on 2026-10-20.
    for b in sc.bars.as_mut().unwrap().get_mut(RALLY).unwrap() {
        b.session = b.session - Days::new(1);
    }
    assert_eq!(
        sc.bars_of(RALLY).last().map(|b| b.session),
        Some(d(2026, 10, 20))
    );
    let (req, drops) = sc.posted().await;
    assert_eq!(drops.explain(RALLY), [dr::BARS_UNAVAILABLE]);
    assert!(!symbols(&req).contains(&RALLY));
    // It was asked for, with the rest of the shortlist.
    assert!(sc.asked().bars[0].0.iter().any(|s| s == RALLY));
    assert_eq!(req.ranked, 9);
    assert!(markers(&req).is_empty(), "{:?}", req.dropped);
}

#[tokio::test]
async fn a_failed_bars_call_fails_the_scan_and_posts_nothing() {
    let mut sc = Scenario::new();
    sc.bars = None;
    let err = run(
        session(),
        now(),
        &sc.held,
        &sc,
        &sc,
        &sc,
        &sc,
        &sc,
        &sc,
        &sc,
        &sc,
        &sc.cfg,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ScanError::Source(_)), "{err:?}");
    // Nothing after the bars was asked: no walk, no post.
    let asked = sc.asked();
    assert_eq!(asked.bars.len(), 1);
    assert!(asked.actions.is_empty() && asked.snapshots.is_empty());
    assert!(asked.earnings.is_empty() && asked.news.is_empty());
}

/// A permutation of `v` from `seed` (Fisher-Yates on a fixed LCG).
fn shuffled<T>(mut v: Vec<T>, seed: u64) -> Vec<T> {
    let mut state = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    for i in (1..v.len()).rev() {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let j = (state >> 33) as usize % (i + 1);
        v.swap(i, j);
    }
    v
}

#[tokio::test]
async fn shuffled_sources_post_the_same_bytes() {
    let sc = Scenario::new();
    let (req, drops) = sc.posted().await;
    let bytes = serde_json::to_vec(&req).unwrap();
    for seed in 1..=5 {
        let mut sc = Scenario::new();
        sc.today = shuffled(sc.today, seed);
        sc.prev = shuffled(sc.prev, seed + 100);
        sc.assets = sc.assets.map(|a| shuffled(a, seed + 200));
        sc.actions = sc.actions.map(|a| shuffled(a, seed + 300));
        assert_ne!(
            sc.today.iter().map(|b| &b.symbol).collect::<Vec<_>>(),
            Scenario::new()
                .today
                .iter()
                .map(|b| &b.symbol)
                .collect::<Vec<_>>()
        );
        let (again, again_drops) = sc.posted().await;
        assert_eq!(serde_json::to_vec(&again).unwrap(), bytes, "seed {seed}");
        assert_eq!(again_drops, drops, "seed {seed}");
    }
}

/// The vendor repeating a symbol's grouped rows, on the session and the one
/// before, in either order: the copy with the most volume is the symbol's
/// row, the symbol is posted once, and nothing is recorded for the copies.
/// Only `universe`, the session's grouped rows, counts them.
#[tokio::test]
async fn a_repeated_grouped_row_is_one_symbol_in_either_order() {
    let (want, want_drops) = Scenario::new().posted().await;
    for copies_first in [false, true] {
        let mut sc = Scenario::new();
        let today_row = sc.row(RALLY).clone();
        let prev_row = sc.prev.iter().find(|b| b.symbol == RALLY).unwrap().clone();
        // Today: a copy that alone would pass every rule (a second RALLY
        // row, place and candidate), and one alone under the dollar-volume
        // floor. Before: half the close (alone, a +100% move).
        let today_copies = [
            DailyBar {
                volume: today_row.volume - dec!(1000000),
                ..today_row.clone()
            },
            DailyBar {
                volume: dec!(1),
                ..today_row
            },
        ];
        let prev_copy = DailyBar {
            close: prev_row.close / dec!(2),
            volume: dec!(1),
            ..prev_row
        };
        if copies_first {
            sc.today.splice(0..0, today_copies);
            sc.prev.insert(0, prev_copy);
        } else {
            sc.today.extend(today_copies);
            sc.prev.push(prev_copy);
        }
        let (mut got, drops) = sc.posted().await;
        assert_eq!(
            got.universe,
            want.universe + 2,
            "copies_first={copies_first}"
        );
        assert_eq!(
            symbols(&got).iter().filter(|s| **s == RALLY).count(),
            1,
            "copies_first={copies_first}"
        );
        assert!(
            drops.explain(RALLY).is_empty(),
            "copies_first={copies_first}"
        );
        assert_eq!(drops, want_drops, "copies_first={copies_first}");
        got.universe = want.universe;
        assert_eq!(
            serde_json::to_vec(&got).unwrap(),
            serde_json::to_vec(&want).unwrap(),
            "copies_first={copies_first}"
        );
    }
}

#[tokio::test]
async fn run_posts_the_ledgers_counts() {
    let sc = Scenario::new();
    let (with_ledger, drops) = sc.posted().await;
    let sc = Scenario::new();
    let req = run(
        session(),
        now(),
        &sc.held,
        &sc,
        &sc,
        &sc,
        &sc,
        &sc,
        &sc,
        &sc,
        &sc,
        &sc.cfg,
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_vec(&req).unwrap(),
        serde_json::to_vec(&with_ledger).unwrap()
    );
    assert_eq!(&req.dropped, drops.counts());
}

/// `bars` with every price multiplied so the last close is `close`. A pure
/// scaling keeps every pattern: ATR multiples, percentages, RSI and the
/// Bollinger position are all unchanged by it.
fn scaled_to(bars: Vec<DailyBar>, close: Decimal) -> Vec<DailyBar> {
    let k = close / bars[bars.len() - 1].close;
    bars.into_iter()
        .map(|b| DailyBar {
            open: b.open * k,
            high: b.high * k,
            low: b.low * k,
            close: b.close * k,
            ..b
        })
        .collect()
}

/// Stage 1 on the captured market: Massive's grouped bars for 2026-10-01
/// (12,583 rows), served as the session's, with the session before built
/// from the same rows closed at their open (the movers flow test's way).
/// Every symbol is listed, tradable and shortable, and the facts read
/// answers with no symbol's facts. A symbol that could reach the shortlist
/// gets one of the seven synthetic series by its place in symbol order,
/// scaled to its close.
#[tokio::test]
async fn the_captured_market_screens_to_a_liquid_shortlist() {
    let market = fx::grouped_daily();
    let mut sc = Scenario::new();
    sc.held = HashSet::new();
    sc.today = market
        .iter()
        .map(|b| DailyBar {
            session: session(),
            ..b.clone()
        })
        .collect();
    sc.prev = market
        .iter()
        .map(|b| DailyBar {
            session: d(2026, 10, 20),
            close: b.open,
            ..b.clone()
        })
        .collect();
    sc.assets = Some(
        market
            .iter()
            .map(|b| listed(&b.symbol, true, Some(true)))
            .collect(),
    );
    sc.facts = Some(HashMap::new());
    sc.cfg = ScanConfig {
        top_n: 5,
        swing: SwingConfig {
            // The most the config allows, which the captured market fills
            // with names to spare (`below_shortlist` below).
            shortlist: MAX_SWING_SHORTLIST,
            // At most two of a family, as asserted below.
            max_per_setup: 2,
            ..SwingConfig::defaults()
        },
        ..scan_cfg()
    };
    let series: [fn() -> Vec<DailyBar>; 7] = [
        sx::pullback,
        || sx::reflect(&sx::pullback()),
        sx::base,
        || sx::reflect(&sx::base()),
        sx::climax,
        || sx::reflect(&sx::climax()),
        sx::flat,
    ];
    let swing = &sc.cfg.swing;
    let mut charted: Vec<&DailyBar> = market
        .iter()
        .filter(|b| {
            contracts::registry::is_equity_symbol(&b.symbol)
                && b.close >= swing.min_price
                && b.close * b.volume >= swing.min_dollar_volume
        })
        .collect();
    charted.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    let mut bars = BTreeMap::new();
    for (i, b) in charted.iter().enumerate() {
        let shape = if b.symbol == BENCHMARK {
            sx::flat()
        } else {
            series[i % series.len()]()
        };
        bars.insert(
            b.symbol.clone(),
            labeled(&b.symbol, scaled_to(shape, b.close)),
        );
    }
    sc.bars = Some(bars);

    let (req, drops) = sc.posted().await;
    assert_eq!(req.universe, 12_583);
    assert!(markers(&req).is_empty(), "{:?}", req.dropped);

    // The shortlist: IDEA_SWING_SHORTLIST names by session dollar volume,
    // each over the price floor and the dollar-volume floor and within the
    // one-day move cap. SPY is one of them, so the benchmark is asked for
    // once, in its place.
    let asked = sc.asked();
    let (shortlist, _, _) = &asked.bars[0];
    assert_eq!(shortlist.len(), swing.shortlist);
    assert_eq!(shortlist.iter().filter(|s| *s == BENCHMARK).count(), 1);
    let today: HashMap<&str, &DailyBar> = sc.today.iter().map(|b| (b.symbol.as_str(), b)).collect();
    let prev: HashMap<&str, Decimal> = sc
        .prev
        .iter()
        .map(|b| (b.symbol.as_str(), b.close))
        .collect();
    let dollar_volume = |s: &str| today[s].close * today[s].volume;
    for s in shortlist {
        let b = today[s.as_str()];
        assert!(b.close >= swing.min_price, "{s}");
        assert!(dollar_volume(s) >= swing.min_dollar_volume, "{s}");
        let change = (b.close / prev[s.as_str()] - Decimal::ONE) * dec!(100);
        assert!(change.abs() <= swing.max_abs_change_pct, "{s}: {change}");
    }
    assert!(shortlist
        .windows(2)
        .all(|w| dollar_volume(&w[0]) >= dollar_volume(&w[1])));
    assert!(shortlist[..20].iter().any(|s| s == "NVDA"));
    assert_eq!(
        drops.count(dr::BELOW_SHORTLIST) as usize,
        charted.len()
            - swing.shortlist
            - charted
                .iter()
                .filter(|b| {
                    let chg = (b.close / prev[b.symbol.as_str()] - Decimal::ONE) * dec!(100);
                    chg.abs() > swing.max_abs_change_pct
                })
                .count()
    );
    for reason in [
        dr::NOT_EQUITY_SYMBOL,
        dr::PRICE_BELOW_FLOOR,
        dr::MOVE_TOO_EXTENDED,
        dr::DOLLAR_VOLUME_BELOW_FLOOR,
        dr::NO_SETUP,
    ] {
        assert!(drops.count(reason) > 0, "no {reason}");
    }

    // Five posted, at most two of a family, each a setup at its scaled
    // close (G1 is checked by `posted`).
    assert_eq!(req.candidates.len(), 5);
    let mut families: BTreeMap<String, usize> = BTreeMap::new();
    for c in &req.candidates {
        let name = c.rank_facts["setup"]["name"].as_str().unwrap();
        let family = SetupName::parse(name).unwrap().family().as_str();
        *families.entry(family.to_string()).or_default() += 1;
        assert_eq!(c.rank_facts["exclusions_checked"]["universe_facts"], true);
        assert!(c.rank_facts["facts"].is_null());
    }
    assert!(families.values().all(|n| *n <= 2), "{families:?}");

    // The same market in another order posts the same bytes.
    let bytes = serde_json::to_vec(&req).unwrap();
    sc.today = shuffled(std::mem::take(&mut sc.today), 7);
    sc.prev = shuffled(std::mem::take(&mut sc.prev), 8);
    sc.assets = sc.assets.take().map(|a| shuffled(a, 9));
    let (again, again_drops) = sc.posted().await;
    assert_eq!(serde_json::to_vec(&again).unwrap(), bytes);
    assert_eq!(again_drops, drops);
}

/// DECISIONS 27: the live funnel's blackout looks only at reports not yet
/// out. At the 17:00 ET scan clock, REPORTS' report on the session is out if
/// it came before the open, and still ahead if it comes after the close.
#[tokio::test]
async fn the_blackout_skips_a_report_already_out() {
    let mut sc = Scenario::new();
    sc.earnings = vec![EarningsEvent {
        time: ReportTime::BeforeOpen,
        ..earnings_on(REPORTS, session())
    }];
    let (_, drops) = sc.posted().await;
    assert!(
        !drops.explain(REPORTS).contains(&dr::EARNINGS_BLACKOUT),
        "{:?}",
        drops.explain(REPORTS)
    );
    let mut sc = Scenario::new();
    sc.earnings = vec![earnings_on(REPORTS, session())];
    let (_, drops) = sc.posted().await;
    assert_eq!(drops.explain(REPORTS), [dr::EARNINGS_BLACKOUT]);
}
