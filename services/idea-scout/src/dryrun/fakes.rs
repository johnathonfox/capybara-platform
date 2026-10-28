//! A fake market for the dry run's tests: every real read the funnels make
//! ([`super::replay::Vendors`]), served from tables built in code, with what
//! each read was asked recorded. Crate-internal so it can use the setups'
//! synthetic series (`swing::setups::fixtures`) beside the captured
//! corporate actions (`context_sources::fixtures`).
//!
//! The built market ([`market`]) runs three sessions, Thursday 2026-10-15,
//! Friday 10-16 and Monday 10-19, plus Wednesday 10-14 before them and the
//! week after for the forward bars; its symbols are named for what the run
//! should make of them (see [`market`]). The read is on Saturday 10-24, so
//! the vendors' bars are adjusted for every split up to then.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use chrono::{DateTime, Datelike, Days, NaiveDate, NaiveTime, TimeZone, Utc};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use context_sources::fixtures as fx;
use context_sources::{
    AssetListSource, CorporateAction, CorporateActionKind, CorporateActionsSource, DailyBar,
    DailyBarSource, EarningsEvent, EarningsSource, FailureKind, GroupedDailySource, ListedAsset,
    MultiDailyBarSource, NewsItem, NewsSource, ReportTime, SourceError, SourceResult, SplitRates,
    Vendor,
};

use crate::config::{Funnel, ScanConfig, SwingConfig};
use crate::facts::{FactsError, UniverseFacts, UniverseFactsSource};
use crate::swing::setups::fixtures as sx;

pub(crate) fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

/// The sessions: Thursday, Friday, and Monday 2026-10-19 (the 10-19 reverse
/// splits' ex-date).
pub(crate) fn s1() -> NaiveDate {
    d(2026, 10, 15)
}
pub(crate) fn s2() -> NaiveDate {
    d(2026, 10, 16)
}
pub(crate) fn s3() -> NaiveDate {
    d(2026, 10, 19)
}

/// The day the run reads on: the vendors' bars are on its basis.
pub(crate) fn today() -> NaiveDate {
    d(2026, 10, 24)
}

/// When the run starts: Saturday 10-24, 14:00Z.
pub(crate) fn started() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 24, 14, 0, 0).unwrap()
}

/// The scan's `now` for a session whose scan day is `day`: 08:30 New York
/// (EDT), 12:30Z.
pub(crate) fn scan_now(day: NaiveDate) -> DateTime<Utc> {
    day.and_hms_opt(12, 30, 0).unwrap().and_utc()
}

/// Every grouped day and the market's level on it, which every ordinary
/// symbol's close follows: +1% on S1, -0.99% on S2, +2% on S3.
const LEVELS: [(u32, Decimal); 8] = [
    (14, dec!(1.00)),
    (15, dec!(1.01)),
    (16, dec!(1.00)),
    (19, dec!(1.02)),
    (20, dec!(1.01)),
    (21, dec!(1.03)),
    (22, dec!(1.02)),
    (23, dec!(1.04)),
];

/// A pullback (trend_pullback) with news every day.
pub(crate) const PULL: &str = "PULL";
/// A pullback with no news at all: `no_recent_news` wherever it is walked.
pub(crate) const QUIET: &str = "QUIET";
/// A pullback whose only article is published an hour after S1's scan
/// (10-16 13:30Z): no news at S1, news at S2.
pub(crate) const LATE: &str = "LATE";
/// A rally to resistance (a short setup), shortable.
pub(crate) const RALLY: &str = "RALLY";
/// A base break.
pub(crate) const BASE: &str = "BASE";
/// The 2026-10-19 reverse split, 60 to 1 (the captured feed): on today's
/// basis it trades at 30; at S1 (scan day 10-16) the split is undone, to
/// 0.5, under both price floors.
pub(crate) const AMTD: &str = "AMTD";
/// A mover: 10, 13, 10, 13, ... (+30%, -23%), under the swing funnel's
/// one-day limit.
pub(crate) const MOVR: &str = "MOVR";
/// A right (lowercase suffix, not an equity symbol) doubling and halving:
/// it takes a movers slot, as on the live screener.
pub(crate) const WARNR: &str = "WARNr";
/// Listed from S3 only: not in S1's or S2's grouped bars, and no previous
/// close on S3.
pub(crate) const NEWCO: &str = "NEWCO";
/// A 1-for-2 forward split ex 2026-10-27, after the read: not undone on any
/// session (the vendors have not applied it).
pub(crate) const FUTR: &str = "FUTR";
pub(crate) const BENCHMARK: &str = "SPY";

/// Every series' bars (and grouped rows) trade this many shares.
const ROW_VOLUME: Decimal = dec!(1500000);

/// Every source the funnels read, faked, with what each was asked.
pub(crate) struct Market {
    pub grouped: BTreeMap<NaiveDate, Vec<DailyBar>>,
    /// Each symbol's daily bars as the vendor serves them today, oldest
    /// first; served ending at the `until` asked, at that day's market level.
    pub series: BTreeMap<String, Vec<DailyBar>>,
    pub levels: BTreeMap<NaiveDate, Decimal>,
    pub assets: Vec<ListedAsset>,
    pub facts: HashMap<String, UniverseFacts>,
    pub actions: Vec<CorporateAction>,
    pub earnings: Vec<EarningsEvent>,
    /// Each symbol's articles, by publication time.
    pub news: BTreeMap<String, Vec<DateTime<Utc>>>,
    /// The earnings calendar fails.
    pub earnings_down: bool,
    /// The multi-symbol bars fail for this `until`.
    pub many_down_on: Option<NaiveDate>,
    /// The bars of a symbol with no series of its own.
    pub default_series: Option<Vec<DailyBar>>,
    /// An article a day for a symbol with no news of its own.
    pub news_for_all: bool,
    pub asked: Mutex<Asked>,
}

/// What the market was asked, in order.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Asked {
    pub grouped: Vec<NaiveDate>,
    /// Per-symbol bars: symbol and `until`.
    pub bars: Vec<(String, NaiveDate)>,
    /// Per-symbol bars read to now: a replay must never.
    pub unbounded_bars: usize,
    pub many: Vec<(Vec<String>, NaiveDate)>,
    /// News: symbol and `until`.
    pub news: Vec<(String, DateTime<Utc>)>,
    /// News read to now: a replay must never.
    pub unbounded_news: usize,
    pub assets: usize,
    pub facts: usize,
    pub actions: Vec<(NaiveDate, NaiveDate)>,
    pub earnings: Vec<(NaiveDate, NaiveDate)>,
}

impl Asked {
    /// Every read.
    pub fn total(&self) -> usize {
        self.grouped.len()
            + self.bars.len()
            + self.unbounded_bars
            + self.many.len()
            + self.news.len()
            + self.unbounded_news
            + self.assets
            + self.facts
            + self.actions.len()
            + self.earnings.len()
    }
}

/// A grouped row: open at the close, a 1% range either side.
pub(crate) fn row(symbol: &str, day: NaiveDate, close: Decimal, volume: Decimal) -> DailyBar {
    DailyBar {
        symbol: symbol.into(),
        session: day,
        open: close,
        high: close * dec!(1.01),
        low: close * dec!(0.99),
        close,
        volume,
        vwap: Some(close),
        trades: None,
    }
}

/// `bars` as `symbol`'s, the last on `until`, one calendar day apart, every
/// price times `level`.
fn relabeled(symbol: &str, bars: &[DailyBar], until: NaiveDate, level: Decimal) -> Vec<DailyBar> {
    let n = bars.len();
    bars.iter()
        .enumerate()
        .map(|(i, b)| DailyBar {
            symbol: symbol.into(),
            session: until - Days::new((n - 1 - i) as u64),
            open: b.open * level,
            high: b.high * level,
            low: b.low * level,
            close: b.close * level,
            ..b.clone()
        })
        .collect()
}

pub(crate) fn listed(symbol: &str) -> ListedAsset {
    ListedAsset {
        symbol: symbol.into(),
        exchange: "NASDAQ".into(),
        tradable: true,
        name: Some(format!("{symbol} Inc")),
        shortable: Some(true),
        easy_to_borrow: Some(true),
    }
}

pub(crate) fn split(
    symbol: &str,
    kind: CorporateActionKind,
    ex: NaiveDate,
    processed: NaiveDate,
    old_rate: Decimal,
    new_rate: Decimal,
) -> CorporateAction {
    CorporateAction {
        id: format!("test-{symbol}-{ex}"),
        kind,
        date: ex,
        process_date: processed,
        symbols: vec![symbol.into()],
        acquirer: None,
        rates: Some(SplitRates { old_rate, new_rate }),
    }
}

/// The scan's knobs for the built market: the defaults, at 08:30, with two
/// candidates a scan and two movers a side, so the walks and the movers
/// list have edges to find.
pub(crate) fn scan_cfg() -> ScanConfig {
    ScanConfig {
        run_at_et: NaiveTime::from_hms_opt(8, 30, 0).unwrap(),
        top_n: 2,
        movers_top: 2,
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
        funnel: Funnel::Movers,
        swing: SwingConfig::defaults(),
    }
}

/// The built market (the module's doc and each symbol's).
pub(crate) fn market() -> Market {
    let levels: BTreeMap<NaiveDate, Decimal> = LEVELS
        .iter()
        .map(|(day, l)| (d(2026, 10, *day), *l))
        .collect();
    let flat = |close: Decimal| sx::series(&[close; sx::BARS], dec!(0.3), dec!(0.3));
    let series: BTreeMap<String, Vec<DailyBar>> = [
        (PULL, sx::pullback()),
        (QUIET, sx::pullback()),
        (LATE, sx::pullback()),
        (RALLY, sx::reflect(&sx::pullback())),
        (BASE, sx::base()),
        (AMTD, flat(dec!(30))),
        (MOVR, flat(dec!(10))),
        (BENCHMARK, flat(dec!(400))),
    ]
    .into_iter()
    .map(|(s, bars)| (s.to_string(), bars))
    .collect();

    let mut grouped: BTreeMap<NaiveDate, Vec<DailyBar>> = BTreeMap::new();
    for (i, (&day, &level)) in levels.iter().enumerate() {
        let rows = grouped.entry(day).or_default();
        for s in [PULL, QUIET, LATE, RALLY, BASE, AMTD] {
            let last = series[s].last().unwrap().close;
            let volume = if s == AMTD { dec!(2000000) } else { ROW_VOLUME };
            rows.push(row(s, day, last * level, volume));
        }
        let odd = i % 2 == 1;
        rows.push(row(
            MOVR,
            day,
            if odd { dec!(13) } else { dec!(10) },
            ROW_VOLUME,
        ));
        rows.push(row(
            WARNR,
            day,
            if odd { dec!(2) } else { dec!(1) },
            dec!(1000),
        ));
        if day >= s3() {
            rows.push(row(NEWCO, day, dec!(50) * level, ROW_VOLUME));
        }
    }

    let mut assets: Vec<ListedAsset> = [PULL, QUIET, LATE, RALLY, BASE, AMTD, MOVR, NEWCO]
        .into_iter()
        .map(listed)
        .collect();
    assets.push(listed(BENCHMARK));

    let mut actions = fx::corporate_actions("named");
    actions.push(split(
        FUTR,
        CorporateActionKind::ForwardSplit,
        d(2026, 10, 27),
        d(2026, 10, 20),
        dec!(1),
        dec!(2),
    ));

    // Every symbol but QUIET and LATE: an article a day at 12:00Z.
    let mut news: BTreeMap<String, Vec<DateTime<Utc>>> = BTreeMap::new();
    for s in [PULL, RALLY, BASE, AMTD, MOVR, NEWCO] {
        news.insert(
            s.into(),
            (1..=23)
                .map(|day| Utc.with_ymd_and_hms(2026, 10, day, 12, 0, 0).unwrap())
                .collect(),
        );
    }
    news.insert(
        LATE.into(),
        vec![Utc.with_ymd_and_hms(2026, 10, 16, 13, 30, 0).unwrap()],
    );

    Market {
        grouped,
        series,
        levels,
        assets,
        facts: HashMap::from([(
            PULL.to_string(),
            UniverseFacts {
                as_of: d(2026, 10, 23),
                exchange: Some("XNAS".into()),
                asset_class: Some("CS".into()),
                market_cap_usd: Some(dec!(50000000000)),
                shares_outstanding: Some(500_000_000),
                cap_tier: Some("large".into()),
                sic_code: Some("3674".into()),
                adv20: Some(ROW_VOLUME),
            },
        )]),
        actions,
        earnings: vec![EarningsEvent {
            symbol: PULL.into(),
            date: d(2026, 11, 30),
            time: ReportTime::AfterClose,
            eps_estimate: None,
            revenue_estimate: None,
            fiscal_quarter: None,
            fiscal_year: None,
            eps_actual: None,
            revenue_actual: None,
        }],
        news,
        earnings_down: false,
        many_down_on: None,
        default_series: None,
        news_for_all: false,
        asked: Mutex::new(Asked::default()),
    }
}

/// The captured whole market (Massive's grouped bars for 2026-10-01,
/// 12,583 rows) on each day of the built market's calendar, every close
/// moved by -3% to +3% by symbol and day; NVDA's captured 80 bars for every
/// symbol; every equity symbol listed; the captured six weeks of corporate
/// actions and the earnings calendar; news every day for everyone. Sized
/// like a real session, for measuring a run's calls and memory.
pub(crate) fn captured_market() -> Market {
    let mut m = market();
    let base = fx::grouped_daily();
    m.grouped = m
        .levels
        .keys()
        .map(|&day| {
            let rows = base
                .iter()
                .map(|b| {
                    let seed: u32 = b.symbol.bytes().map(u32::from).sum::<u32>() + day.ordinal();
                    let k = Decimal::ONE + Decimal::from(i64::from(seed % 7) - 3) / dec!(100);
                    DailyBar {
                        session: day,
                        open: b.open * k,
                        high: b.high * k,
                        low: b.low * k,
                        close: b.close * k,
                        ..b.clone()
                    }
                })
                .collect();
            (day, rows)
        })
        .collect();
    m.series = BTreeMap::from([(BENCHMARK.to_string(), fx::nvda_daily_bars())]);
    m.default_series = Some(fx::nvda_daily_bars());
    m.assets = base
        .iter()
        .filter(|b| contracts::registry::is_equity_symbol(&b.symbol))
        .map(|b| listed(&b.symbol))
        .collect();
    m.facts = HashMap::new();
    m.actions = fx::corporate_actions("market");
    m.earnings = fx::earnings_calendar();
    m.news = BTreeMap::new();
    m.news_for_all = true;
    m
}

pub(crate) fn upstream_down(vendor: Vendor) -> SourceError {
    SourceError {
        vendor,
        kind: FailureKind::Upstream,
        status: Some(503),
        message: "service unavailable".into(),
    }
}

impl Market {
    pub(crate) fn asked(&self) -> Asked {
        self.asked.lock().unwrap().clone()
    }

    fn bars_until(&self, symbol: &str, limit: u32, until: NaiveDate) -> Option<Vec<DailyBar>> {
        let bars = self.series.get(symbol).or(self.default_series.as_ref())?;
        let level = self.levels.get(&until).copied().unwrap_or(Decimal::ONE);
        let mut out = relabeled(symbol, bars, until, level);
        let skip = out.len().saturating_sub(limit as usize);
        Some(out.split_off(skip))
    }

    fn articles(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        until: Option<DateTime<Utc>>,
        limit: u32,
    ) -> Vec<NewsItem> {
        let daily: Vec<DateTime<Utc>>;
        let all = match self.news.get(symbol) {
            Some(v) => v.as_slice(),
            None if self.news_for_all => {
                daily = (1..=23)
                    .map(|day| Utc.with_ymd_and_hms(2026, 10, day, 12, 0, 0).unwrap())
                    .collect();
                daily.as_slice()
            }
            None => &[],
        };
        let mut at: Vec<DateTime<Utc>> = all
            .iter()
            .copied()
            .filter(|t| since <= *t && until.is_none_or(|u| *t <= u))
            .collect();
        at.sort_by(|a, b| b.cmp(a));
        at.into_iter()
            .take(limit as usize)
            .map(|published_at| NewsItem {
                vendor: Vendor::Alpaca,
                publisher: None,
                headline: format!("{symbol} news"),
                summary: None,
                url: None,
                published_at,
                symbols: vec![symbol.into()],
                sentiment: None,
            })
            .collect()
    }
}

impl GroupedDailySource for Market {
    async fn grouped_daily(&self, day: NaiveDate) -> SourceResult<Vec<DailyBar>> {
        self.asked.lock().unwrap().grouped.push(day);
        Ok(self.grouped.get(&day).cloned().unwrap_or_default())
    }
}

impl DailyBarSource for Market {
    /// To "now": the bars end on 10-23. A replay must never ask this.
    async fn daily_bars(&self, symbol: &str, limit: u32) -> SourceResult<Vec<DailyBar>> {
        self.asked.lock().unwrap().unbounded_bars += 1;
        Ok(self
            .bars_until(symbol, limit, d(2026, 10, 23))
            .unwrap_or_default())
    }

    async fn daily_bars_until(
        &self,
        symbol: &str,
        limit: u32,
        until: NaiveDate,
    ) -> SourceResult<Vec<DailyBar>> {
        self.asked
            .lock()
            .unwrap()
            .bars
            .push((symbol.to_string(), until));
        Ok(self.bars_until(symbol, limit, until).unwrap_or_default())
    }
}

impl MultiDailyBarSource for Market {
    async fn daily_bars_many(
        &self,
        symbols: &[String],
        limit: u32,
        until: NaiveDate,
    ) -> SourceResult<BTreeMap<String, Vec<DailyBar>>> {
        self.asked
            .lock()
            .unwrap()
            .many
            .push((symbols.to_vec(), until));
        if self.many_down_on == Some(until) {
            return Err(upstream_down(Vendor::Alpaca));
        }
        Ok(symbols
            .iter()
            .filter_map(|s| Some((s.clone(), self.bars_until(s, limit, until)?)))
            .collect())
    }
}

impl NewsSource for Market {
    /// To now. A replay must never ask this.
    async fn news(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        limit: u32,
    ) -> SourceResult<Vec<NewsItem>> {
        self.asked.lock().unwrap().unbounded_news += 1;
        Ok(self.articles(symbol, since, None, limit))
    }

    async fn news_until(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        limit: u32,
    ) -> SourceResult<Vec<NewsItem>> {
        self.asked
            .lock()
            .unwrap()
            .news
            .push((symbol.to_string(), until));
        Ok(self.articles(symbol, since, Some(until), limit))
    }
}

impl AssetListSource for Market {
    async fn assets(&self) -> SourceResult<Vec<ListedAsset>> {
        self.asked.lock().unwrap().assets += 1;
        Ok(self.assets.clone())
    }
}

impl UniverseFactsSource for Market {
    async fn universe_facts(
        &self,
        symbols: &[String],
    ) -> Result<HashMap<String, UniverseFacts>, FactsError> {
        self.asked.lock().unwrap().facts += 1;
        Ok(symbols
            .iter()
            .filter_map(|s| Some((s.clone(), self.facts.get(s)?.clone())))
            .collect())
    }
}

impl CorporateActionsSource for Market {
    async fn corporate_actions(
        &self,
        from: NaiveDate,
        to: NaiveDate,
    ) -> SourceResult<Vec<CorporateAction>> {
        self.asked.lock().unwrap().actions.push((from, to));
        Ok(self
            .actions
            .iter()
            .filter(|a| from <= a.process_date && a.process_date <= to)
            .cloned()
            .collect())
    }
}

impl EarningsSource for Market {
    async fn earnings(&self, from: NaiveDate, to: NaiveDate) -> SourceResult<Vec<EarningsEvent>> {
        self.asked.lock().unwrap().earnings.push((from, to));
        if self.earnings_down {
            return Err(upstream_down(Vendor::Finnhub));
        }
        Ok(self.earnings.clone())
    }
}
