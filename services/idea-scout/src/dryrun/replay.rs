//! The dry run's sources (F-44 D slice 3, the plan's decisions 1 to 10):
//! what a funnel replaying a past session reads in place of each live
//! source, memoized, counted and kept for `--twice`.
//!
//! Three layers:
//!
//! - [`Vendors`]: every real read the two funnels make, as one bundle
//!   ([`Live`] over the vendor adapters in the binary, a fake in tests).
//! - [`Memo`]: the run's vendor answers, by their arguments. An answer asked
//!   for again costs no call, so [`Memo::calls`] is what the whole run cost
//!   the vendors. Only answers are kept: a failed read is never served from
//!   it, so a funnel's retry asks the vendor again.
//! - [`View`]: what one funnel's scan of one session reads, as every one of
//!   its sources. It counts every read the funnel makes, answered from the
//!   memo or not ([`Finished::calls`]: what the scan costs live), keeps the
//!   answer each read got ([`Transcript`]), and answers as a replay of that
//!   session must:
//!   - grouped, per-symbol and multi-symbol bars with every split after the
//!     scan morning taken back out (decision 7); the per-symbol bars ended
//!     at the session (decision 6), as the multi-symbol ones already are;
//!   - the movers list rebuilt from the session's grouped bars (decision 1);
//!   - no quotes at all (decision 2);
//!   - news ended at the scan's `now` (decision 3);
//!   - corporate actions as processed by the scan morning, out of one query
//!     for the whole run (decision 8). A merger processed later was
//!     unseeable then; any other kind may have been listed ahead, and those
//!     naming a swing candidate are recorded beside the result
//!     ([`listed_ahead`]);
//!   - the asset list, the facts hash and the earnings calendar as they are
//!     today (the design says so for the first two; the run line records
//!     all three).
//!
//! `--twice` (decision 10) runs a funnel again on [`View::replay`] of the
//! first run's transcript: the same answers, every list among them reversed,
//! and no vendor at all. A read the first run did not make fails there, and
//! is counted ([`View::misses`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use rust_decimal::Decimal;

use context_sources::alpaca::Alpaca;
use context_sources::finnhub::Finnhub;
use context_sources::massive::Massive;
use context_sources::{
    AssetListSource, CorporateAction, CorporateActionKind, CorporateActionsSource, DailyBar,
    DailyBarSource, EarningsEvent, EarningsSource, FailureKind, GroupedDailySource, ListedAsset,
    Mover, Movers, MoversSource, MultiDailyBarSource, NewsItem, NewsSource, Snapshot,
    SnapshotSource, SourceError, SourceResult, Vendor,
};

use crate::config::SwingConfig;
use crate::facts::{FactsError, RedisFacts, UniverseFacts, UniverseFactsSource};
use crate::scan::{r6, PREV_SESSION_LOOKBACK_DAYS};
use crate::swing::stage1::one_per_symbol;
use crate::swing::stage2::shift;
use crate::universe::change_pct;

use super::lines::{Calls, ListedAhead, MoversCut, SplitUndone};

// ---------- the real reads ----------

/// Every real read the two funnels make: whole-market grouped bars,
/// per-symbol and multi-symbol daily bars, news, the broker's asset list,
/// corporate actions, the earnings calendar and the universe facts. Never
/// the movers screener or quotes: a replay cannot ask them about the past
/// (decisions 1 and 2).
pub trait Vendors:
    GroupedDailySource
    + DailyBarSource
    + MultiDailyBarSource
    + NewsSource
    + AssetListSource
    + CorporateActionsSource
    + EarningsSource
    + UniverseFactsSource
    + Sync
{
}

impl<T> Vendors for T where
    T: GroupedDailySource
        + DailyBarSource
        + MultiDailyBarSource
        + NewsSource
        + AssetListSource
        + CorporateActionsSource
        + EarningsSource
        + UniverseFactsSource
        + Sync
{
}

/// The adapters the live scout reads, as one [`Vendors`], wired as
/// `main.rs` wires the scan: Massive's grouped bars; Alpaca's bars, news,
/// asset list and corporate actions; Finnhub's calendar; the facts hash.
pub struct Live {
    pub alpaca: Alpaca,
    pub massive: Massive,
    pub finnhub: Finnhub,
    pub facts: RedisFacts,
}

impl GroupedDailySource for Live {
    fn grouped_daily(
        &self,
        session: NaiveDate,
    ) -> impl Future<Output = SourceResult<Vec<DailyBar>>> + Send {
        self.massive.grouped_daily(session)
    }
}

impl DailyBarSource for Live {
    fn daily_bars(
        &self,
        symbol: &str,
        limit: u32,
    ) -> impl Future<Output = SourceResult<Vec<DailyBar>>> + Send {
        self.alpaca.daily_bars(symbol, limit)
    }

    /// Alpaca's own end bound. The trait's default would read to now and
    /// cut, which loses bars for an old enough session.
    fn daily_bars_until(
        &self,
        symbol: &str,
        limit: u32,
        until: NaiveDate,
    ) -> impl Future<Output = SourceResult<Vec<DailyBar>>> + Send {
        self.alpaca.daily_bars_until(symbol, limit, until)
    }
}

impl MultiDailyBarSource for Live {
    fn daily_bars_many(
        &self,
        symbols: &[String],
        limit: u32,
        until: NaiveDate,
    ) -> impl Future<Output = SourceResult<BTreeMap<String, Vec<DailyBar>>>> + Send {
        self.alpaca.daily_bars_many(symbols, limit, until)
    }
}

impl NewsSource for Live {
    fn news(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        limit: u32,
    ) -> impl Future<Output = SourceResult<Vec<NewsItem>>> + Send {
        self.alpaca.news(symbol, since, limit)
    }

    /// Alpaca's own end bound and page size (the default would page from
    /// `since` to now, one article a request).
    fn news_until(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        limit: u32,
    ) -> impl Future<Output = SourceResult<Vec<NewsItem>>> + Send {
        self.alpaca.news_until(symbol, since, until, limit)
    }
}

impl AssetListSource for Live {
    fn assets(&self) -> impl Future<Output = SourceResult<Vec<ListedAsset>>> + Send {
        self.alpaca.assets()
    }
}

impl CorporateActionsSource for Live {
    fn corporate_actions(
        &self,
        from: NaiveDate,
        to: NaiveDate,
    ) -> impl Future<Output = SourceResult<Vec<CorporateAction>>> + Send {
        self.alpaca.corporate_actions(from, to)
    }
}

impl EarningsSource for Live {
    fn earnings(
        &self,
        from: NaiveDate,
        to: NaiveDate,
    ) -> impl Future<Output = SourceResult<Vec<EarningsEvent>>> + Send {
        self.finnhub.earnings(from, to)
    }
}

impl UniverseFactsSource for Live {
    fn universe_facts(
        &self,
        symbols: &[String],
    ) -> impl Future<Output = Result<HashMap<String, UniverseFacts>, FactsError>> + Send {
        self.facts.universe_facts(symbols)
    }
}

// ---------- small pieces ----------

/// A mutex's guard, poisoned or not: every table here is whole after any
/// statement that writes it, so a panic elsewhere leaves nothing half done.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Which call budget a read is counted against: the vendor that answers it
/// live (the facts hash is Redis).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Massive,
    Alpaca,
    Finnhub,
    Redis,
}

fn bump(calls: &mut Calls, source: Source) {
    match source {
        Source::Massive => calls.massive += 1,
        Source::Alpaca => calls.alpaca += 1,
        Source::Finnhub => calls.finnhub += 1,
        Source::Redis => calls.redis += 1,
    }
}

/// `a + b`, field by field.
pub fn add_calls(a: &mut Calls, b: Calls) {
    a.massive += b.massive;
    a.alpaca += b.alpaca;
    a.finnhub += b.finnhub;
    a.redis += b.redis;
}

/// What a read the first pass did not make answers in the second: an
/// error, never a vendor call.
fn not_recorded(vendor: Vendor) -> SourceError {
    SourceError {
        vendor,
        kind: FailureKind::Upstream,
        status: None,
        message: "dry run pass 2: not read in pass 1".into(),
    }
}

/// `symbols` sorted, each once: a read's key where the answer does not
/// depend on the order asked.
fn symbol_set(symbols: &[String]) -> Vec<String> {
    symbols
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// A forward or reverse split from the run's corporate actions: the
/// symbol it names, its ex-date and its ratio (decision 7).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Split {
    pub symbol: String,
    pub ex_date: NaiveDate,
    pub old_rate: Decimal,
    pub new_rate: Decimal,
}

impl Split {
    /// What a price on the basis after the split is multiplied by to read
    /// on the basis before it: `new_rate / old_rate` (1/60 for a 60-to-1
    /// reverse split). Volume is divided by it.
    pub fn factor(&self) -> Decimal {
        self.new_rate / self.old_rate
    }
}

/// Every forward and reverse split in `actions` with a usable ratio, each
/// once (the feed can repeat an action; applying one twice would be wrong).
pub fn splits_of(actions: &[CorporateAction]) -> Vec<Split> {
    actions
        .iter()
        .filter(|a| {
            matches!(
                a.kind,
                CorporateActionKind::ForwardSplit | CorporateActionKind::ReverseSplit
            )
        })
        .filter_map(|a| {
            let r = a.rates?;
            (r.old_rate > Decimal::ZERO && r.new_rate > Decimal::ZERO).then_some((a, r))
        })
        .flat_map(|(a, r)| {
            a.symbols.iter().map(move |s| Split {
                symbol: s.clone(),
                ex_date: a.date,
                old_rate: r.old_rate,
                new_rate: r.new_rate,
            })
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Decision 8: of `all` (the run's one query), the actions a scan on
/// `scan_day` asking for processing dates `[from, to]` is answered: those
/// processed in the window and by the scan day. Also the ones in the window
/// processed after it, left out. The feed carries no announcement date, so
/// this is the lower bound of what the live scan saw: a merger processed
/// later was unseeable then (Alpaca lists one only once processed), but any
/// other kind may have been listed ahead ([`listed_ahead`]).
pub fn as_known(
    all: &[CorporateAction],
    from: NaiveDate,
    to: NaiveDate,
    scan_day: NaiveDate,
) -> (Vec<CorporateAction>, Vec<CorporateAction>) {
    let (known, later): (Vec<&CorporateAction>, Vec<&CorporateAction>) = all
        .iter()
        .filter(|a| from <= a.process_date && a.process_date <= to)
        .partition(|a| a.process_date <= scan_day);
    (
        known.into_iter().cloned().collect(),
        later.into_iter().cloned().collect(),
    )
}

/// Of the actions [`as_known`] left out of a swing scan of `session`
/// (`left_out`), those the live scan may well have seen: Alpaca lists a
/// split, spin-off, stock dividend, redemption or worthless removal ahead
/// of processing, up to two months ahead
/// (`context-sources` golden `alpaca_corporate_actions_listed_ahead`),
/// though never a merger (slice 0's captures). For each of `candidates`,
/// every such action naming it and dated in the funnel's windows
/// `[session - lookback, session + lookahead]`, where its rule would have
/// dropped the candidate (`swing::stage2::corporate_action_rule`); each
/// once, by symbol, kind and date.
pub fn listed_ahead(
    left_out: &[CorporateAction],
    candidates: &[String],
    session: NaiveDate,
    cfg: &SwingConfig,
) -> Vec<ListedAhead> {
    use CorporateActionKind as K;
    let from = shift(session, cfg.ca_lookback_days.saturating_neg());
    let to = shift(session, cfg.ca_lookahead_days);
    let mut out = BTreeSet::new();
    for a in left_out {
        if matches!(
            a.kind,
            K::CashMerger | K::StockMerger | K::StockAndCashMerger
        ) || !(from <= a.date && a.date <= to)
        {
            continue;
        }
        for c in candidates {
            let symbol = c.strip_suffix(".US").unwrap_or(c);
            if a.symbols.iter().any(|s| s == symbol) {
                out.insert(ListedAhead {
                    symbol: symbol.to_string(),
                    kind: a.kind.as_str().to_string(),
                    date: a.date,
                    process_date: a.process_date,
                });
            }
        }
    }
    out.into_iter().collect()
}

/// Decision 1: the session's movers screener, rebuilt from its grouped bars
/// and the session before's (both as fetched, one basis). Every symbol in
/// both moves by `(close - previous close) / previous close x 100`; the
/// gainers are the `top` largest moves (ties by symbol), the losers the
/// `top` smallest of the rest. No price, volume, grammar or tradability
/// filter: the screener has none (its 2026-10-01 capture), so a warrant or
/// a lowercase-suffixed right takes a slot as it does live. A repeated row
/// is read as stage 1 reads one (the most volume, then the highest close),
/// so the list does not depend on the vendor's order.
///
/// Also the list as the session line records it: the symbols, gainers then
/// losers, and the last move that made each side.
pub fn rebuild_movers(
    today: &[DailyBar],
    prev: &[DailyBar],
    top: usize,
    as_of: DateTime<Utc>,
) -> (Movers, MoversCut) {
    let prev = one_per_symbol(prev);
    let mut moves: Vec<(Decimal, &DailyBar, Decimal)> = one_per_symbol(today)
        .into_values()
        .filter_map(|b| {
            let p = prev.get(b.symbol.as_str())?.close;
            Some((change_pct(b.close, p)?, b, p))
        })
        .collect();
    moves.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.symbol.cmp(&b.1.symbol)));
    let gainers: Vec<_> = moves.iter().take(top).collect();
    let taken: BTreeSet<&str> = gainers.iter().map(|m| m.1.symbol.as_str()).collect();
    let mut rest: Vec<_> = moves
        .iter()
        .filter(|m| !taken.contains(m.1.symbol.as_str()))
        .collect();
    rest.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.symbol.cmp(&b.1.symbol)));
    let losers: Vec<_> = rest.into_iter().take(top).collect();

    let mover = |(pct, b, p): &(Decimal, &DailyBar, Decimal)| Mover {
        symbol: b.symbol.clone(),
        price: b.close,
        change: b.close - p,
        percent_change: *pct,
    };
    let cut = MoversCut {
        symbols: gainers
            .iter()
            .chain(&losers)
            .map(|m| m.1.symbol.clone())
            .collect(),
        gainer_cut_pct: gainers.last().map(|m| r6(m.0)),
        loser_cut_pct: losers.last().map(|m| r6(m.0)),
    };
    let movers = Movers {
        gainers: gainers.into_iter().map(mover).collect(),
        losers: losers.into_iter().map(mover).collect(),
        as_of,
        // The numbers are Massive's grouped bars; the funnel reads only the
        // symbols.
        vendor: Vendor::Massive,
    };
    (movers, cut)
}

// ---------- the memo ----------

/// One table of answers by their arguments.
type Answers<K, T> = BTreeMap<K, Arc<T>>;

/// A per-symbol bars read: symbol, limit, until.
type BarsKey = (String, u32, NaiveDate);
/// A multi-symbol bars read: the symbols (sorted, each once), limit, until.
type ManyKey = (Vec<String>, u32, NaiveDate);
/// A news read: symbol, since, until, limit.
type NewsKey = (String, DateTime<Utc>, DateTime<Utc>, u32);
type ManyBars = BTreeMap<String, Vec<DailyBar>>;
type FactsMap = HashMap<String, UniverseFacts>;

#[derive(Default)]
struct Store {
    grouped: Answers<NaiveDate, Vec<DailyBar>>,
    bars: Answers<BarsKey, Vec<DailyBar>>,
    many: Answers<ManyKey, ManyBars>,
    news: Answers<NewsKey, Vec<NewsItem>>,
    assets: Answers<(), Vec<ListedAsset>>,
    facts: Answers<Vec<String>, FactsMap>,
    earnings: Answers<(NaiveDate, NaiveDate), Vec<EarningsEvent>>,
    /// Vendor calls made (answered or failed).
    calls: Calls,
}

/// The run's one corporate-actions query (decision 8) and the splits in it
/// (decision 7).
struct Union {
    from: NaiveDate,
    to: NaiveDate,
    actions: Arc<Vec<CorporateAction>>,
    splits: Vec<Split>,
}

/// The run's vendor answers, by their arguments (the module's second
/// layer). The grouped bars, the asset list and the corporate actions are
/// kept for the whole run (sessions share them, and the forward lines read
/// the grouped bars at the end); every other answer belongs to one session
/// and is dropped after it ([`Memo::forget_session`]).
pub struct Memo<'v, V> {
    vendors: &'v V,
    /// The New York day the bars are read on: the vendors adjust them for
    /// every split up to it, and for none after.
    basis_day: NaiveDate,
    union: OnceLock<Union>,
    store: Mutex<Store>,
}

impl<'v, V: Vendors> Memo<'v, V> {
    pub fn new(vendors: &'v V, basis_day: NaiveDate) -> Self {
        Self {
            vendors,
            basis_day,
            union: OnceLock::new(),
            store: Mutex::new(Store::default()),
        }
    }

    /// The answer for `key` in `table`, from the memo or else from
    /// `fetch` (one vendor call, counted against `source` whether or not
    /// it answers). An error is returned, never kept.
    async fn answer<K: Ord, T, E, Fut>(
        &self,
        table: fn(&mut Store) -> &mut Answers<K, T>,
        key: K,
        source: Source,
        fetch: impl FnOnce() -> Fut,
    ) -> Result<Arc<T>, E>
    where
        Fut: Future<Output = Result<T, E>>,
    {
        let hit = table(&mut lock(&self.store)).get(&key).cloned();
        if let Some(v) = hit {
            return Ok(v);
        }
        bump(&mut lock(&self.store).calls, source);
        let v = Arc::new(fetch().await?);
        table(&mut lock(&self.store)).insert(key, Arc::clone(&v));
        Ok(v)
    }

    /// The run's one corporate-actions query, by processing date over
    /// `[from, to]` (the union of every session's window), and the splits
    /// in it. Asked once; a later call is a no-op.
    pub async fn load_union(&self, from: NaiveDate, to: NaiveDate) -> SourceResult<()> {
        if self.union.get().is_some() {
            return Ok(());
        }
        bump(&mut lock(&self.store).calls, Source::Alpaca);
        let actions = self.vendors.corporate_actions(from, to).await?;
        let splits = splits_of(&actions);
        let _ = self.union.set(Union {
            from,
            to,
            actions: Arc::new(actions),
            splits,
        });
        Ok(())
    }

    /// Every forward and reverse split in the run's corporate actions;
    /// empty before [`Memo::load_union`].
    pub fn splits(&self) -> &[Split] {
        self.union.get().map_or(&[], |u| u.splits.as_slice())
    }

    /// The run's corporate actions for a session's window: an error when
    /// the window is not inside the run's query, which would answer it
    /// short.
    fn union_for(&self, from: NaiveDate, to: NaiveDate) -> SourceResult<Arc<Vec<CorporateAction>>> {
        match self.union.get() {
            Some(u) if u.from <= from && to <= u.to => Ok(Arc::clone(&u.actions)),
            Some(u) => Err(SourceError {
                vendor: Vendor::Alpaca,
                kind: FailureKind::Malformed,
                status: None,
                message: format!(
                    "dry run: corporate actions {from}..{to} outside the run's {}..{}",
                    u.from, u.to
                ),
            }),
            None => Err(SourceError {
                vendor: Vendor::Alpaca,
                kind: FailureKind::Upstream,
                status: None,
                message: "dry run: the run's corporate actions were not read".into(),
            }),
        }
    }

    /// One date's grouped bars, as fetched.
    pub async fn grouped(&self, day: NaiveDate) -> SourceResult<Arc<Vec<DailyBar>>> {
        self.answer(
            |s| &mut s.grouped,
            day,
            Source::Massive,
            || self.vendors.grouped_daily(day),
        )
        .await
    }

    /// Every date whose grouped bars the run has read, oldest first.
    pub fn grouped_days(&self) -> Vec<NaiveDate> {
        lock(&self.store).grouped.keys().copied().collect()
    }

    /// One date's grouped bars if they were read: `None` when never asked,
    /// or asked and failed.
    pub fn cached_grouped(&self, day: NaiveDate) -> Option<Arc<Vec<DailyBar>>> {
        lock(&self.store).grouped.get(&day).cloned()
    }

    async fn bars_until(
        &self,
        symbol: &str,
        limit: u32,
        until: NaiveDate,
    ) -> SourceResult<Arc<Vec<DailyBar>>> {
        let key = (symbol.to_string(), limit, until);
        self.answer(
            |s| &mut s.bars,
            key,
            Source::Alpaca,
            || self.vendors.daily_bars_until(symbol, limit, until),
        )
        .await
    }

    async fn many(
        &self,
        symbols: &[String],
        limit: u32,
        until: NaiveDate,
    ) -> SourceResult<Arc<ManyBars>> {
        let key = (symbol_set(symbols), limit, until);
        self.answer(
            |s| &mut s.many,
            key,
            Source::Alpaca,
            || self.vendors.daily_bars_many(symbols, limit, until),
        )
        .await
    }

    async fn news(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
        limit: u32,
    ) -> SourceResult<Arc<Vec<NewsItem>>> {
        let key = (symbol.to_string(), since, until, limit);
        self.answer(
            |s| &mut s.news,
            key,
            Source::Alpaca,
            || self.vendors.news_until(symbol, since, until, limit),
        )
        .await
    }

    async fn assets(&self) -> SourceResult<Arc<Vec<ListedAsset>>> {
        self.answer(
            |s| &mut s.assets,
            (),
            Source::Alpaca,
            || self.vendors.assets(),
        )
        .await
    }

    async fn facts(&self, symbols: &[String]) -> Result<Arc<FactsMap>, FactsError> {
        self.answer(
            |s| &mut s.facts,
            symbol_set(symbols),
            Source::Redis,
            || self.vendors.universe_facts(symbols),
        )
        .await
    }

    async fn earnings(
        &self,
        from: NaiveDate,
        to: NaiveDate,
    ) -> SourceResult<Arc<Vec<EarningsEvent>>> {
        self.answer(
            |s| &mut s.earnings,
            (from, to),
            Source::Finnhub,
            || self.vendors.earnings(from, to),
        )
        .await
    }

    /// Vendor calls the run has made.
    pub fn calls(&self) -> Calls {
        lock(&self.store).calls
    }

    /// Active assets in the list, once it has answered.
    pub fn asset_count(&self) -> Option<u64> {
        lock(&self.store).assets.get(&()).map(|a| a.len() as u64)
    }

    /// Drop the answers that belong to one session (its bars, news, facts
    /// and calendar: each keyed by that session, so no later session asks
    /// for them). The grouped bars, the asset list and the corporate
    /// actions stay.
    pub fn forget_session(&self) {
        let mut s = lock(&self.store);
        s.bars.clear();
        s.many.clear();
        s.news.clear();
        s.facts.clear();
        s.earnings.clear();
    }
}

// ---------- one funnel's view of one session ----------

/// Answers as one scan saw them, by their arguments, failures included: a
/// grouped day, a symbol's bars, ... The first pass keeps one; the second
/// replays it ([`View::replay`]).
type Table<K, T, E = SourceError> = Mutex<BTreeMap<K, Result<Arc<T>, E>>>;

/// Every answer one scan saw (the bars as fetched: the split undo is
/// applied when they are served, in both passes).
#[derive(Default)]
pub struct Transcript {
    grouped: Table<NaiveDate, Vec<DailyBar>>,
    bars: Table<BarsKey, Vec<DailyBar>>,
    many: Table<ManyKey, ManyBars>,
    news: Table<NewsKey, Vec<NewsItem>>,
    assets: Table<(), Vec<ListedAsset>>,
    facts: Table<Vec<String>, FactsMap, FactsFailure>,
    actions: Table<(NaiveDate, NaiveDate), Vec<CorporateAction>>,
    earnings: Table<(NaiveDate, NaiveDate), Vec<EarningsEvent>>,
}

/// A failed facts read, kept so pass 2 can fail the same way (`FactsError`
/// holds a Redis error, which cannot be cloned).
#[derive(Debug, Clone)]
enum FactsFailure {
    Missing { asked: usize },
    Redis(String),
}

impl FactsFailure {
    fn of(e: &FactsError) -> Self {
        match e {
            FactsError::Missing { asked } => Self::Missing { asked: *asked },
            FactsError::Redis(r) => Self::Redis(r.to_string()),
        }
    }

    fn to_error(&self) -> FactsError {
        match self {
            Self::Missing { asked } => FactsError::Missing { asked: *asked },
            Self::Redis(m) => FactsError::Redis(redis::RedisError::from((
                redis::ErrorKind::IoError,
                "universe facts unavailable",
                m.clone(),
            ))),
        }
    }
}

enum Mode<'a> {
    /// Pass 1: read through the memo, keep what was seen.
    Record,
    /// Pass 2: answer only from this transcript, every list reversed.
    Replay(&'a Transcript),
}

/// What a view counted and kept while a scan read it.
#[derive(Default)]
struct Seen {
    calls: Calls,
    misses: u64,
    undone: BTreeMap<(String, NaiveDate), Decimal>,
    movers: Option<MoversCut>,
    /// The corporate actions [`as_known`] left out of this scan's answer;
    /// `None` until it asks.
    left_out: Option<Vec<CorporateAction>>,
}

/// One funnel's scan of one session, through every source it reads (the
/// module's third layer). Pass it as every source argument of
/// `scan::run_with_ledger` or `swing::run_with_ledger`.
pub struct View<'a, V> {
    memo: &'a Memo<'a, V>,
    session: NaiveDate,
    scan_day: NaiveDate,
    now: DateTime<Utc>,
    news_until: DateTime<Utc>,
    mode: Mode<'a>,
    own: Transcript,
    /// The splits taken back out of this session's bars, by symbol: those
    /// after the scan morning (the live scan read its bars before them) and
    /// on or before the basis day (the vendors have applied them; a split
    /// still ahead has not been).
    splits: BTreeMap<String, Vec<Split>>,
    seen: Mutex<Seen>,
}

/// What a first-pass view hands back after its scan.
pub struct Finished {
    pub transcript: Transcript,
    /// Every read the scan made, answered from the memo or not: what the
    /// scan costs live.
    pub calls: Calls,
    /// The rebuilt movers list, when the movers funnel asked for it.
    pub movers: Option<MoversCut>,
    /// The splits undone on a bar the scan read.
    pub splits_undone: Vec<SplitUndone>,
    /// Corporate actions in the window the swing funnel asked for that were
    /// processed after the scan day, left out; `None` when it never asked.
    pub ca_hindsight_excluded: Option<u64>,
    /// Those actions themselves, for [`listed_ahead`]; `None` when it never
    /// asked.
    pub ca_left_out: Option<Vec<CorporateAction>>,
}

/// When a replayed scan of a session runs, and so what it may see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanTime {
    pub session: NaiveDate,
    /// The New York date of the live scan: the first weekday after the
    /// session, or the session itself for a scan time at or after the close
    /// (`run::scan_time`).
    pub scan_day: NaiveDate,
    /// The scan's `now`: `scan_day` at `IDEA_SCAN_AT_ET`, New York.
    pub now: DateTime<Utc>,
    /// Where its news reads end: `now`, or the run's own start when `now`
    /// is still ahead (the latest session's scan day can be).
    pub news_until: DateTime<Utc>,
}

impl<'a, V: Vendors> View<'a, V> {
    fn new(memo: &'a Memo<'a, V>, at: ScanTime, mode: Mode<'a>) -> Self {
        let mut splits: BTreeMap<String, Vec<Split>> = BTreeMap::new();
        for s in memo.splits() {
            if at.scan_day < s.ex_date && s.ex_date <= memo.basis_day {
                splits.entry(s.symbol.clone()).or_default().push(s.clone());
            }
        }
        Self {
            memo,
            session: at.session,
            scan_day: at.scan_day,
            now: at.now,
            news_until: at.news_until,
            mode,
            own: Transcript::default(),
            splits,
            seen: Mutex::new(Seen::default()),
        }
    }

    /// A first-pass view: reads go through the memo, and what each saw is
    /// kept.
    pub fn record(memo: &'a Memo<'a, V>, at: ScanTime) -> Self {
        Self::new(memo, at, Mode::Record)
    }

    /// A second-pass view of `transcript`: no vendor, every list reversed,
    /// a read not in it an error ([`View::misses`]).
    pub fn replay(memo: &'a Memo<'a, V>, transcript: &'a Transcript, at: ScanTime) -> Self {
        Self::new(memo, at, Mode::Replay(transcript))
    }

    /// Reads a second-pass view could not answer: each one the first pass
    /// did not make. None reaches a vendor (the view answers them with an
    /// error); any is a determinism failure. The run line reports their sum
    /// as `twice.pass2_vendor_calls`.
    pub fn misses(&self) -> u64 {
        lock(&self.seen).misses
    }

    pub fn finish(self) -> Finished {
        let seen = self
            .seen
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        Finished {
            transcript: self.own,
            calls: seen.calls,
            movers: seen.movers,
            splits_undone: seen
                .undone
                .into_iter()
                .map(|((symbol, ex_date), factor)| SplitUndone {
                    symbol,
                    ex_date,
                    factor,
                })
                .collect(),
            ca_hindsight_excluded: seen.left_out.as_ref().map(|l| l.len() as u64),
            ca_left_out: seen.left_out,
        }
    }

    fn replaying(&self) -> bool {
        matches!(self.mode, Mode::Replay(_))
    }

    /// The transcript this view answers from: its own (pass 1) or the one
    /// replayed.
    fn answers(&self) -> &Transcript {
        match self.mode {
            Mode::Record => &self.own,
            Mode::Replay(t) => t,
        }
    }

    fn count(&self, source: Source) {
        bump(&mut lock(&self.seen).calls, source);
    }

    /// The answer to one read. Pass 1: the answer this scan already got for
    /// `key`, else `fetch`'s (through the memo), kept either way, failure
    /// included, so a scan asking twice sees one answer. Pass 2: the kept
    /// answer, else `miss`, counted.
    async fn ask<K: Ord, T, E: Clone, Fut>(
        &self,
        table: fn(&Transcript) -> &Table<K, T, E>,
        key: K,
        fetch: impl FnOnce() -> Fut,
        miss: E,
    ) -> Result<Arc<T>, E>
    where
        Fut: Future<Output = Result<Arc<T>, E>>,
    {
        let kept = lock(table(self.answers())).get(&key).cloned();
        if let Some(answer) = kept {
            return answer;
        }
        if self.replaying() {
            lock(&self.seen).misses += 1;
            return Err(miss);
        }
        let answer = fetch().await;
        lock(table(&self.own)).insert(key, answer.clone());
        answer
    }

    /// `bar` on the scan morning's basis: each later split taken back out,
    /// open, high, low, close and VWAP times `new_rate / old_rate`, volume
    /// times its inverse (decision 7). Each split applied is recorded.
    fn undo(&self, bar: &DailyBar) -> DailyBar {
        let mut b = bar.clone();
        let Some(splits) = self.splits.get(&bar.symbol) else {
            return b;
        };
        for s in splits {
            let price = |x: Decimal| x.checked_mul(s.new_rate)?.checked_div(s.old_rate);
            let volume = b
                .volume
                .checked_mul(s.old_rate)
                .and_then(|v| v.checked_div(s.new_rate));
            // Overflow is out of reach at market magnitudes; a bar that
            // somehow reaches it is left as fetched rather than half undone.
            let (Some(open), Some(high), Some(low), Some(close), Some(volume)) = (
                price(b.open),
                price(b.high),
                price(b.low),
                price(b.close),
                volume,
            ) else {
                continue;
            };
            b.vwap = b.vwap.map(|w| price(w).unwrap_or(w));
            (b.open, b.high, b.low, b.close, b.volume) = (open, high, low, close, volume);
            lock(&self.seen)
                .undone
                .insert((s.symbol.clone(), s.ex_date), s.factor());
        }
        b
    }

    fn undo_all(&self, bars: &[DailyBar]) -> Vec<DailyBar> {
        bars.iter().map(|b| self.undo(b)).collect()
    }

    /// `v`, reversed in pass 2: a list's order is the vendor's, never a
    /// fact, so a funnel must not depend on it.
    fn ordered<T: Clone>(&self, v: &[T]) -> Vec<T> {
        let mut out = v.to_vec();
        if self.replaying() {
            out.reverse();
        }
        out
    }
}

impl<V: Vendors> GroupedDailySource for View<'_, V> {
    /// The date's grouped bars with the later splits undone, the rows
    /// reversed in pass 2.
    async fn grouped_daily(&self, day: NaiveDate) -> SourceResult<Vec<DailyBar>> {
        self.count(Source::Massive);
        let rows = self
            .ask(
                |t| &t.grouped,
                day,
                || self.memo.grouped(day),
                not_recorded(Vendor::Massive),
            )
            .await?;
        let mut rows = self.undo_all(&rows);
        if self.replaying() {
            rows.reverse();
        }
        Ok(rows)
    }
}

impl<V: Vendors> MoversSource for View<'_, V> {
    /// [`rebuild_movers`] over the grouped bars this scan already read: the
    /// session's, and the session before's (the nearest earlier date with
    /// rows, as `scan::previous_session` walks). The live screener is never
    /// asked; its call is still counted, as the scan makes it live.
    async fn movers(&self, top: u32) -> SourceResult<Movers> {
        self.count(Source::Alpaca);
        let read = |day: NaiveDate| {
            lock(&self.answers().grouped)
                .get(&day)
                .cloned()
                .and_then(Result::ok)
                .filter(|rows| !rows.is_empty())
        };
        let today = read(self.session);
        let prev = (1..=PREV_SESSION_LOOKBACK_DAYS)
            .find_map(|back| read(self.session - Duration::days(back)));
        let (Some(today), Some(prev)) = (today, prev) else {
            return Err(SourceError {
                vendor: Vendor::Alpaca,
                kind: FailureKind::Upstream,
                status: None,
                message: "dry run: no grouped bars to rebuild the movers from".into(),
            });
        };
        let top = usize::try_from(top).unwrap_or(usize::MAX);
        let (movers, cut) = rebuild_movers(&today, &prev, top, self.now);
        lock(&self.seen).movers = Some(cut);
        Ok(movers)
    }
}

impl<V: Vendors> DailyBarSource for View<'_, V> {
    /// The symbol's bars to the session, not to now (decision 6), with the
    /// later splits undone. A bar series keeps its order in both passes.
    async fn daily_bars(&self, symbol: &str, limit: u32) -> SourceResult<Vec<DailyBar>> {
        self.count(Source::Alpaca);
        let until = self.session;
        let bars = self
            .ask(
                |t| &t.bars,
                (symbol.to_string(), limit, until),
                || self.memo.bars_until(symbol, limit, until),
                not_recorded(Vendor::Alpaca),
            )
            .await?;
        Ok(self.undo_all(&bars))
    }
}

impl<V: Vendors> MultiDailyBarSource for View<'_, V> {
    /// The vendor's answer with the later splits undone. Keyed by the set
    /// of symbols, not their order. The answer is a map by symbol, so it has
    /// no order of its own for pass 2 to reverse.
    async fn daily_bars_many(
        &self,
        symbols: &[String],
        limit: u32,
        until: NaiveDate,
    ) -> SourceResult<BTreeMap<String, Vec<DailyBar>>> {
        // As the adapter: no symbols, no call.
        if symbols.is_empty() {
            return Ok(BTreeMap::new());
        }
        self.count(Source::Alpaca);
        let all = self
            .ask(
                |t| &t.many,
                (symbol_set(symbols), limit, until),
                || self.memo.many(symbols, limit, until),
                not_recorded(Vendor::Alpaca),
            )
            .await?;
        Ok(all
            .iter()
            .map(|(s, bars)| (s.clone(), self.undo_all(bars)))
            .collect())
    }
}

impl<V: Vendors> SnapshotSource for View<'_, V> {
    /// No quotes (decision 2): a past session's quote cannot be asked for,
    /// and today's would be wrong. An empty answer is no quote for anyone,
    /// with no degraded marker; the call is counted, as the scan makes it
    /// live.
    async fn snapshots(&self, symbols: &[String]) -> SourceResult<Vec<Snapshot>> {
        if !symbols.is_empty() {
            self.count(Source::Alpaca);
        }
        Ok(Vec::new())
    }
}

impl<V: Vendors> NewsSource for View<'_, V> {
    /// The vendor's news about `symbol` from `since` to the scan's `now`,
    /// not to the real now (decision 3).
    async fn news(
        &self,
        symbol: &str,
        since: DateTime<Utc>,
        limit: u32,
    ) -> SourceResult<Vec<NewsItem>> {
        self.count(Source::Alpaca);
        let until = self.news_until;
        let items = self
            .ask(
                |t| &t.news,
                (symbol.to_string(), since, until, limit),
                || self.memo.news(symbol, since, until, limit),
                not_recorded(Vendor::Alpaca),
            )
            .await?;
        Ok(items.as_ref().clone())
    }
}

impl<V: Vendors> AssetListSource for View<'_, V> {
    /// Today's list, read once for the run; reversed in pass 2.
    async fn assets(&self) -> SourceResult<Vec<ListedAsset>> {
        self.count(Source::Alpaca);
        let list = self
            .ask(
                |t| &t.assets,
                (),
                || self.memo.assets(),
                not_recorded(Vendor::Alpaca),
            )
            .await?;
        Ok(self.ordered(&list))
    }
}

impl<V: Vendors> UniverseFactsSource for View<'_, V> {
    /// Today's facts hash. Keyed by the set of symbols asked.
    async fn universe_facts(
        &self,
        symbols: &[String],
    ) -> Result<HashMap<String, UniverseFacts>, FactsError> {
        // As `RedisFacts`: asked for nothing, it does not connect.
        if symbols.is_empty() {
            return Ok(HashMap::new());
        }
        self.count(Source::Redis);
        let facts = self
            .ask(
                |t| &t.facts,
                symbol_set(symbols),
                || async {
                    self.memo
                        .facts(symbols)
                        .await
                        .map_err(|e| FactsFailure::of(&e))
                },
                FactsFailure::Redis("dry run pass 2: not read in pass 1".into()),
            )
            .await
            .map_err(|f| f.to_error())?;
        Ok(facts.as_ref().clone())
    }
}

impl<V: Vendors> CorporateActionsSource for View<'_, V> {
    /// [`as_known`] on the scan day, from the run's one query; reversed in
    /// pass 2. The actions left out for being processed later are kept
    /// ([`Finished::ca_left_out`]).
    async fn corporate_actions(
        &self,
        from: NaiveDate,
        to: NaiveDate,
    ) -> SourceResult<Vec<CorporateAction>> {
        self.count(Source::Alpaca);
        let known = self
            .ask(
                |t| &t.actions,
                (from, to),
                || async {
                    let all = self.memo.union_for(from, to)?;
                    let (known, later) = as_known(&all, from, to, self.scan_day);
                    lock(&self.seen).left_out = Some(later);
                    Ok(Arc::new(known))
                },
                not_recorded(Vendor::Alpaca),
            )
            .await?;
        Ok(self.ordered(&known))
    }
}

impl<V: Vendors> EarningsSource for View<'_, V> {
    /// Today's calendar for the window: a past window's dates as they
    /// finally stood, not as the scan morning knew them (the run line and
    /// G0's naming say so). Reversed in pass 2.
    async fn earnings(&self, from: NaiveDate, to: NaiveDate) -> SourceResult<Vec<EarningsEvent>> {
        self.count(Source::Finnhub);
        let events = self
            .ask(
                |t| &t.earnings,
                (from, to),
                || self.memo.earnings(from, to),
                not_recorded(Vendor::Finnhub),
            )
            .await?;
        // Today's actuals came after the replayed session: whether a report
        // was out then is read from its date and time alone.
        let mut events = self.ordered(&events);
        for e in &mut events {
            e.eps_actual = None;
            e.revenue_actual = None;
        }
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use rust_decimal_macros::dec;

    use super::*;
    use crate::dryrun::fakes::{self, d, market, row, s1, s2, s3, scan_now, today};
    use crate::swing::stage2::ca_query_window;

    /// S's scan at 08:30 on `scan_day`, news to then.
    fn at(session: NaiveDate, scan_day: NaiveDate) -> ScanTime {
        ScanTime {
            session,
            scan_day,
            now: scan_now(scan_day),
            news_until: scan_now(scan_day),
        }
    }

    fn of<'r>(rows: &'r [DailyBar], symbol: &str) -> &'r DailyBar {
        rows.iter().find(|b| b.symbol == symbol).unwrap()
    }

    /// A memo over `m` with the run's corporate actions read.
    async fn memo(m: &fakes::Market) -> Memo<'_, fakes::Market> {
        let memo = Memo::new(m, today());
        memo.load_union(d(2026, 9, 1), d(2026, 12, 31))
            .await
            .unwrap();
        memo
    }

    /// By hand: today against the session before, each row's move is
    /// A +10%, B +10%, XYZr +50% (a right: not an equity symbol, but it
    /// takes a slot), D -5%, E -5%, F -20%, G +1%; H has no row before and
    /// Z no positive close before, so neither moves. A's thin second row
    /// and D's thin earlier one are not the symbol's (the most volume is).
    /// Two a side: gainers XYZr, then A over B on the tie; losers F, then D
    /// over E on the tie.
    #[test]
    fn the_movers_list_is_rebuilt_from_the_grouped_bars() {
        let day = s1();
        let before = d(2026, 10, 14);
        let today_rows = vec![
            row("A", day, dec!(110), dec!(1000)),
            row("A", day, dec!(500), dec!(10)),
            row("B", day, dec!(11), dec!(1000)),
            row("XYZr", day, dec!(3), dec!(1000)),
            row("D", day, dec!(95), dec!(1000)),
            row("E", day, dec!(9.5), dec!(1000)),
            row("F", day, dec!(8), dec!(1000)),
            row("G", day, dec!(101), dec!(1000)),
            row("H", day, dec!(50), dec!(1000)),
            row("Z", day, dec!(50), dec!(1000)),
        ];
        let prev_rows = vec![
            row("A", before, dec!(100), dec!(1000)),
            row("B", before, dec!(10), dec!(1000)),
            row("XYZr", before, dec!(2), dec!(1000)),
            row("D", before, dec!(1000), dec!(1)),
            row("D", before, dec!(100), dec!(1000)),
            row("E", before, dec!(10), dec!(1000)),
            row("F", before, dec!(10), dec!(1000)),
            row("G", before, dec!(100), dec!(1000)),
            row("Z", before, dec!(0), dec!(1000)),
        ];
        assert!(!contracts::registry::is_equity_symbol("XYZr"));
        let now = scan_now(s2());
        let (movers, cut) = rebuild_movers(&today_rows, &prev_rows, 2, now);
        assert_eq!(cut.symbols, ["XYZr", "A", "F", "D"]);
        assert_eq!(cut.gainer_cut_pct, Some(dec!(10)));
        assert_eq!(cut.loser_cut_pct, Some(dec!(-5)));
        let a = &movers.gainers[1];
        assert_eq!(
            (a.symbol.as_str(), a.price, a.change, a.percent_change),
            ("A", dec!(110), dec!(10), dec!(10))
        );
        assert_eq!(movers.losers[0].percent_change, dec!(-20));
        assert_eq!(movers.as_of, now);

        // The vendor's order is not a fact: reversed, the same list.
        let mut t = today_rows.clone();
        t.reverse();
        let mut p = prev_rows.clone();
        p.reverse();
        assert_eq!(rebuild_movers(&t, &p, 2, now), (movers, cut));

        // More slots than moves: every move is a gainer (the rule has no
        // sign, as decision 1 states it; a whole market never comes close),
        // each once, and no loser is left.
        let (_, all) = rebuild_movers(&today_rows, &prev_rows, 20, now);
        assert_eq!(all.symbols, ["XYZr", "A", "B", "G", "D", "E", "F"]);
        assert_eq!(all.gainer_cut_pct, Some(dec!(-20)));
        assert_eq!(all.loser_cut_pct, None);
        // No move at all: no cut.
        let (_, none) = rebuild_movers(&today_rows, &[], 2, now);
        assert!(none.symbols.is_empty() && none.gainer_cut_pct.is_none());
    }

    /// Decision 7. AMTD's 60-to-1 reverse split is ex 10-19, after S1's
    /// scan morning (10-16): S1's grouped row, bars and multi-symbol bars
    /// are read back on the old basis (prices / 60, volume x 60). S2's scan
    /// morning is the ex-date itself, so nothing is undone there. FUTR's
    /// split is ex 10-27, after the read (10-24): the vendors have not
    /// applied it, so it is undone nowhere. TODAY's 1-to-4 split goes ex on
    /// the read day itself (processed 10-22): the vendors have applied it,
    /// so it is undone (prices x 4, volume / 4).
    #[tokio::test]
    async fn later_splits_are_undone_and_no_others() {
        const TODAY: &str = "TODAY";
        let mut m = market();
        for (day, rows) in m.grouped.iter_mut() {
            rows.push(row(fakes::FUTR, *day, dec!(40), dec!(1000)));
        }
        m.grouped
            .get_mut(&s1())
            .unwrap()
            .push(row(TODAY, s1(), dec!(20), dec!(1000)));
        m.actions.push(fakes::split(
            TODAY,
            CorporateActionKind::ForwardSplit,
            today(),
            d(2026, 10, 22),
            dec!(1),
            dec!(4),
        ));
        let memo = memo(&m).await;

        let view = View::record(&memo, at(s1(), s2()));
        let rows = view.grouped_daily(s1()).await.unwrap();
        let fetched = of(&m.grouped[&s1()], fakes::AMTD).clone();
        let amtd = of(&rows, fakes::AMTD);
        assert_eq!(fetched.close, dec!(30.30));
        assert_eq!(
            (amtd.open, amtd.high, amtd.low, amtd.close, amtd.volume),
            (
                fetched.open / dec!(60),
                fetched.high / dec!(60),
                fetched.low / dec!(60),
                dec!(0.505),
                dec!(120000000)
            )
        );
        assert_eq!(amtd.vwap, Some(dec!(0.505)));
        assert_eq!(of(&rows, fakes::FUTR).close, dec!(40));
        let on_the_read_day = of(&rows, TODAY);
        assert_eq!(
            (on_the_read_day.close, on_the_read_day.volume),
            (dec!(80), dec!(250))
        );
        assert_eq!(of(&rows, fakes::PULL), of(&m.grouped[&s1()], fakes::PULL));

        let bars = view.daily_bars(fakes::AMTD, 80).await.unwrap();
        assert_eq!(bars.len(), 80);
        assert_eq!(bars.last().unwrap().session, s1());
        assert_eq!(bars.last().unwrap().close, dec!(30.30) / dec!(60));
        assert_eq!(bars[0].volume, dec!(60000000));
        let many = view
            .daily_bars_many(&[fakes::PULL.into(), fakes::AMTD.into()], 80, s1())
            .await
            .unwrap();
        assert_eq!(many[fakes::AMTD], bars);
        assert_eq!(many[fakes::PULL].last().unwrap().close, dec!(97.364));

        let seen = view.finish();
        assert_eq!(
            seen.splits_undone,
            [
                SplitUndone {
                    symbol: fakes::AMTD.into(),
                    ex_date: s3(),
                    factor: Decimal::ONE / dec!(60),
                },
                SplitUndone {
                    symbol: TODAY.into(),
                    ex_date: today(),
                    factor: dec!(4),
                }
            ]
        );
        // Read to the session, never to now.
        let asked = m.asked();
        assert_eq!(asked.bars, [(fakes::AMTD.to_string(), s1())]);
        assert_eq!(asked.unbounded_bars, 0);

        // On the ex-date's own scan morning the split is already in.
        let view = View::record(&memo, at(s2(), s3()));
        let rows = view.grouped_daily(s2()).await.unwrap();
        assert_eq!(&rows, &m.grouped[&s2()]);
        assert!(view.finish().splits_undone.is_empty());
    }

    /// Decision 8: a scan on S1's morning (10-16) is answered the actions
    /// in its window processed by then (CTVA's spin-off, 10-01); the 10-19
    /// reverse splits and FUTR's split (processed 10-20) are left out and
    /// counted. Out of the run's one query, not a call per scan.
    #[tokio::test]
    async fn corporate_actions_are_answered_as_known_on_the_scan_morning() {
        let m = market();
        let memo = memo(&m).await;
        let cfg = fakes::scan_cfg();
        let (from, to) = ca_query_window(s1(), &cfg.swing);

        let view = View::record(&memo, at(s1(), s2()));
        let known = view.corporate_actions(from, to).await.unwrap();
        assert_eq!(known.len(), 1);
        assert_eq!(known[0].kind, CorporateActionKind::SpinOff);
        let seen = view.finish();
        assert_eq!(seen.ca_hindsight_excluded, Some(7));
        assert_eq!(seen.calls.alpaca, 1);

        // On S3's morning (10-20) everything in the window is known.
        let (from3, to3) = ca_query_window(s3(), &cfg.swing);
        let view = View::record(&memo, at(s3(), d(2026, 10, 20)));
        assert_eq!(view.corporate_actions(from3, to3).await.unwrap().len(), 8);
        assert_eq!(view.finish().ca_hindsight_excluded, Some(0));
        // One vendor call for both: the run's union.
        assert_eq!(m.asked().actions.len(), 1);

        // The pure filter, at its edges: processed on the scan day is
        // known; outside the window is neither known nor counted.
        let a = |processed: NaiveDate| {
            fakes::split(
                "X",
                CorporateActionKind::ForwardSplit,
                processed,
                processed,
                dec!(1),
                dec!(2),
            )
        };
        let all = [
            a(d(2026, 10, 9)),
            a(d(2026, 10, 10)),
            a(d(2026, 10, 16)),
            a(d(2026, 10, 17)),
            a(d(2026, 10, 31)),
        ];
        let (known, later) = as_known(&all, d(2026, 10, 10), d(2026, 10, 30), d(2026, 10, 16));
        assert_eq!(
            known.iter().map(|k| k.process_date).collect::<Vec<_>>(),
            [d(2026, 10, 10), d(2026, 10, 16)]
        );
        assert_eq!(
            later.iter().map(|k| k.process_date).collect::<Vec<_>>(),
            [d(2026, 10, 17)]
        );
        // A session's window outside the run's query is refused, not
        // answered short.
        let view = View::record(&memo, at(s1(), s2()));
        assert!(view.corporate_actions(d(2026, 8, 1), to).await.is_err());
    }

    /// Of the actions processed after a scan's day, the ones Alpaca may
    /// have listed ahead: not a merger, naming a candidate, and dated in
    /// the funnel's windows `[S - 30, S + 20]` (both ends in). The feed's
    /// repeat is listed once; a `.US` candidate matches its bare symbol.
    #[test]
    fn actions_left_out_are_listed_ahead_where_they_name_a_candidate() {
        use CorporateActionKind as K;
        let cfg = SwingConfig::defaults();
        assert_eq!((cfg.ca_lookback_days, cfg.ca_lookahead_days), (30, 20));
        let s = d(2026, 10, 22);
        let act = |symbol: &str, kind: K, date: NaiveDate, processed: NaiveDate| {
            fakes::split(symbol, kind, date, processed, dec!(1), dec!(2))
        };
        let left_out = vec![
            // The 2026-10-23 capture's: ex 11-05 processed 11-04, and a
            // stock dividend processed two weeks after its own date.
            act("QUAL", K::ForwardSplit, d(2026, 11, 5), d(2026, 11, 4)),
            act("QUAL", K::ForwardSplit, d(2026, 11, 5), d(2026, 11, 4)),
            act("SCCO", K::StockDividend, d(2026, 11, 3), d(2026, 11, 19)),
            // Each end of the windows.
            act("MSGS", K::SpinOff, s + Duration::days(20), d(2026, 11, 10)),
            act(
                "EDGE",
                K::WorthlessRemoval,
                s - Duration::days(30),
                d(2026, 10, 26),
            ),
            // One day past either end.
            act(
                "LATE",
                K::ReverseSplit,
                s + Duration::days(21),
                d(2026, 11, 12),
            ),
            act(
                "OLD",
                K::Redemption,
                s - Duration::days(31),
                d(2026, 10, 26),
            ),
            // A merger is never listed ahead.
            act("TAKE", K::CashMerger, d(2026, 10, 30), d(2026, 10, 30)),
            // Not a candidate.
            act("OTHER", K::ForwardSplit, d(2026, 11, 5), d(2026, 11, 4)),
        ];
        let candidates: Vec<String> = ["QUAL", "SCCO.US", "MSGS", "EDGE", "LATE", "OLD", "TAKE"]
            .map(String::from)
            .to_vec();
        let listed = listed_ahead(&left_out, &candidates, s, &cfg);
        let got: Vec<(&str, &str, NaiveDate)> = listed
            .iter()
            .map(|a| (a.symbol.as_str(), a.kind.as_str(), a.date))
            .collect();
        assert_eq!(
            got,
            [
                ("EDGE", "worthless_removal", s - Duration::days(30)),
                ("MSGS", "spin_off", s + Duration::days(20)),
                ("QUAL", "forward_split", d(2026, 11, 5)),
                ("SCCO", "stock_dividend", d(2026, 11, 3)),
            ]
        );
        assert_eq!(listed[3].process_date, d(2026, 11, 19));
        assert!(listed_ahead(&left_out, &[], s, &cfg).is_empty());
    }

    /// Decision 3: news is read to the scan's `now`. LATE's only article
    /// came an hour after S1's scan, so S1 has none for it; S2's scan sees
    /// it.
    #[tokio::test]
    async fn news_ends_at_the_scans_now() {
        let m = market();
        let memo = memo(&m).await;
        let since = scan_now(s2()) - Duration::days(7);
        let view = View::record(&memo, at(s1(), s2()));
        assert!(view.news(fakes::LATE, since, 1).await.unwrap().is_empty());
        let pull = view.news(fakes::PULL, since, 1).await.unwrap();
        assert_eq!(pull.len(), 1);
        assert!(pull[0].published_at <= scan_now(s2()));
        let view = View::record(&memo, at(s2(), s3()));
        let since = scan_now(s3()) - Duration::days(7);
        assert_eq!(view.news(fakes::LATE, since, 1).await.unwrap().len(), 1);
        let asked = m.asked();
        assert_eq!(asked.unbounded_news, 0);
        assert_eq!(
            asked.news.iter().map(|(_, u)| *u).collect::<Vec<_>>(),
            [scan_now(s2()), scan_now(s2()), scan_now(s3())]
        );
    }

    /// Every read a scan makes is counted against its scan; only a read no
    /// scan made before reaches the vendor, and the memo counts those.
    #[tokio::test]
    async fn a_scan_counts_every_read_and_the_memo_only_the_calls() {
        let m = market();
        let memo = memo(&m).await;
        let (from, to) = (s1(), s1() + Duration::days(14));
        for _ in 0..2 {
            let view = View::record(&memo, at(s1(), s2()));
            view.grouped_daily(s1()).await.unwrap();
            view.grouped_daily(s1()).await.unwrap();
            view.earnings(from, to).await.unwrap();
            view.movers(20).await.unwrap_err();
            assert!(view
                .snapshots(&[fakes::PULL.into()])
                .await
                .unwrap()
                .is_empty());
            view.snapshots(&[]).await.unwrap();
            view.universe_facts(&[]).await.unwrap();
            let calls = view.finish().calls;
            assert_eq!(
                calls,
                Calls {
                    massive: 2,
                    alpaca: 2,
                    finnhub: 1,
                    redis: 0
                }
            );
        }
        assert_eq!(
            memo.calls(),
            Calls {
                massive: 1,
                alpaca: 1,
                finnhub: 1,
                redis: 0
            }
        );
        assert_eq!(m.asked().grouped, [s1()]);
        // A session's answers go; the grouped bars stay for the forward
        // window.
        memo.forget_session();
        let view = View::record(&memo, at(s1(), s2()));
        view.earnings(from, to).await.unwrap();
        assert_eq!(m.asked().earnings.len(), 2);
        assert!(memo.cached_grouped(s1()).is_some());
    }

    /// DECISIONS 27: today's calendar has actuals the scan morning did not;
    /// the view drops them, so whether a report was out is read from its
    /// date and time at the scan's clock alone.
    #[tokio::test]
    async fn a_replayed_calendar_has_no_actuals() {
        let scan_day = d(2026, 10, 20);
        let mut m = market();
        m.earnings = vec![EarningsEvent {
            symbol: fakes::PULL.into(),
            date: scan_day,
            time: context_sources::ReportTime::BeforeOpen,
            eps_estimate: Some(dec!(0.5)),
            revenue_estimate: None,
            fiscal_quarter: None,
            fiscal_year: None,
            eps_actual: Some(dec!(0.6)),
            revenue_actual: Some(dec!(100)),
        }];
        let memo = memo(&m).await;
        let view = View::record(&memo, at(s3(), scan_day));
        let events = view
            .earnings(s3(), s3() + Duration::days(14))
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            (events[0].eps_actual, events[0].revenue_actual),
            (None, None)
        );
        assert_eq!(events[0].eps_estimate, Some(dec!(0.5)));
        // 08:30 ET on the scan day, before the open: still ahead then.
        assert!(crate::context::next_earnings(
            &events,
            fakes::PULL,
            s3(),
            scan_now(scan_day),
            true
        )
        .is_some());
    }

    /// Decision 10: pass 2 answers from what pass 1 saw, every list
    /// reversed, a failure as a failure, and never asks the vendor; a read
    /// pass 1 did not make fails and is counted.
    #[tokio::test]
    async fn a_replay_reverses_every_list_and_calls_no_vendor() {
        let mut m = market();
        m.earnings_down = true;
        let memo = memo(&m).await;
        let cfg = fakes::scan_cfg();
        let (from, to) = ca_query_window(s3(), &cfg.swing);
        let first = View::record(&memo, at(s3(), d(2026, 10, 20)));
        let rows = first.grouped_daily(s3()).await.unwrap();
        let assets = first.assets().await.unwrap();
        let actions = first.corporate_actions(from, to).await.unwrap();
        let earnings = first.earnings(s3(), s3()).await.unwrap_err();
        let facts = first
            .universe_facts(&[fakes::PULL.into(), fakes::BASE.into()])
            .await
            .unwrap();
        let bars = first.daily_bars(fakes::PULL, 80).await.unwrap();
        let seen = first.finish();
        let calls = m.asked().total();

        let again = View::replay(&memo, &seen.transcript, at(s3(), d(2026, 10, 20)));
        fn rev<T>(mut v: Vec<T>) -> Vec<T> {
            v.reverse();
            v
        }
        assert_eq!(again.grouped_daily(s3()).await.unwrap(), rev(rows));
        assert_eq!(again.assets().await.unwrap(), rev(assets));
        assert_eq!(
            again.corporate_actions(from, to).await.unwrap(),
            rev(actions)
        );
        assert_eq!(again.earnings(s3(), s3()).await.unwrap_err(), earnings);
        // Keyed by the set asked, in any order.
        assert_eq!(
            again
                .universe_facts(&[fakes::BASE.into(), fakes::PULL.into()])
                .await
                .unwrap(),
            facts
        );
        // A bar series is never reversed.
        assert_eq!(again.daily_bars(fakes::PULL, 80).await.unwrap(), bars);
        assert_eq!(again.misses(), 0);
        // Not read in pass 1: an error, counted, and no call.
        let missed = again.grouped_daily(s2()).await.unwrap_err();
        assert_eq!(missed.vendor, Vendor::Massive);
        assert!(again.universe_facts(&[fakes::RALLY.into()]).await.is_err());
        assert_eq!(again.misses(), 2);
        assert_eq!(m.asked().total(), calls);
    }

    #[test]
    fn splits_are_read_once_each_with_their_ratio() {
        let ex = d(2026, 10, 19);
        let rs = fakes::split(
            "RS",
            CorporateActionKind::ReverseSplit,
            ex,
            ex,
            dec!(60),
            dec!(1),
        );
        let mut no_rates = rs.clone();
        no_rates.rates = None;
        let zero = fakes::split(
            "Z",
            CorporateActionKind::ForwardSplit,
            ex,
            ex,
            dec!(0),
            dec!(2),
        );
        let spin = CorporateAction {
            kind: CorporateActionKind::SpinOff,
            ..fakes::split("S", CorporateActionKind::SpinOff, ex, ex, dec!(1), dec!(2))
        };
        let splits = splits_of(&[rs.clone(), rs, no_rates, zero, spin]);
        assert_eq!(
            splits,
            [Split {
                symbol: "RS".into(),
                ex_date: ex,
                old_rate: dec!(60),
                new_rate: dec!(1),
            }]
        );
        assert_eq!(splits[0].factor(), Decimal::ONE / dec!(60));
    }
}
