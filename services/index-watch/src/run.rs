//! The tick: `loop { tick; sleep }`, like idea-scout. A failed step is
//! logged, metered and written into the heartbeat, and the next tick tries
//! again; nothing here is fatal.
//!
//! One tick reads core-api's session phase, one snapshot call for every
//! watched name, the daily bars once per New York day, and one news call for
//! the whole set: three or four vendor requests every two minutes.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use chrono::{DateTime, NaiveDate, Utc};
use context_sources::alpaca::Alpaca;
use context_sources::{DailyBar, MultiDailyBarSource, Snapshot, SnapshotSource};
use contracts::watch::{
    kind, DeskScores, NewRecommendation, NewWatchEvent, WatchBoard, WatchHeartbeat,
};

use crate::board;
use crate::composite;
use crate::config::WatchConfig;
use crate::core_api::CoreApi;
use crate::detect::{Clock, Detector, Phase, Reference};
use crate::news;
use crate::scores::{self, IndexFacts, NameFacts, StanceTracker};
use rust_decimal::Decimal;

pub struct Watch {
    pub cfg: WatchConfig,
    pub core: CoreApi,
    pub alpaca: Alpaca,
    detector: Detector,
    gaps: crate::gaps::GapWatch,
    bars: BTreeMap<String, Vec<DailyBar>>,
    bars_day: Option<NaiveDate>,
    /// The fund's longer daily history for the trend chart (display only,
    /// DECISIONS 45), read once per New York day like `bars`.
    trend_bars: Vec<DailyBar>,
    trend_day: Option<NaiveDate>,
    news_until: Option<DateTime<Utc>>,
    last_news_poll_ns: Option<i64>,
    watched: HashSet<String>,
    /// The desk's stance tracker, seeded from core-api on the first desk
    /// tick (DECISIONS 45).
    tracker: Option<StanceTracker>,
    /// FINRA short-sale volume: the client, the days core-api holds (read
    /// once), and the days with no file.
    finra: reqwest::Client,
    short_held: Option<BTreeSet<NaiveDate>>,
    short_missing: BTreeSet<NaiveDate>,
    /// When the earnings calendar was last read.
    earnings_read_ns: Option<i64>,
    /// The New York day the fundamentals were queued for, and the names
    /// still to read that day.
    fundamentals_day: Option<NaiveDate>,
    fundamentals_todo: Vec<String>,
    /// The per-stock earnings history's day and the names still to read.
    history_day: Option<NaiveDate>,
    history_todo: Vec<String>,
    /// The constituents' earnings rows from the last calendar read, for
    /// the risk score (W10); `None` until one succeeds.
    earnings_rows: Option<Vec<contracts::watch::WatchEarnings>>,
    /// The broker's market calendar, read once per New York day (the date
    /// it was read for, and what it said; `None` inside when unreadable).
    calendar: Option<(NaiveDate, Option<crate::calendar::Calendar>)>,
}

impl Watch {
    pub fn new(cfg: WatchConfig, core: CoreApi, alpaca: Alpaca) -> Self {
        // The market markers are shown, never read for news or short sales.
        let watched = cfg
            .all_symbols()
            .into_iter()
            .filter(|s| !cfg.market.contains(s))
            .collect();
        Self {
            cfg,
            core,
            alpaca,
            detector: Detector::new(),
            gaps: crate::gaps::GapWatch::new(),
            bars: BTreeMap::new(),
            bars_day: None,
            trend_bars: Vec::new(),
            trend_day: None,
            news_until: None,
            last_news_poll_ns: None,
            watched,
            tracker: None,
            finra: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .user_agent("capybara-index-watch")
                .build()
                .unwrap_or_default(),
            short_held: None,
            short_missing: BTreeSet::new(),
            earnings_read_ns: None,
            fundamentals_day: None,
            fundamentals_todo: Vec::new(),
            history_day: None,
            history_todo: Vec::new(),
            earnings_rows: None,
            calendar: None,
        }
    }

    pub async fn run(mut self) {
        loop {
            self.tick(Utc::now()).await;
            tokio::time::sleep(self.cfg.tick).await;
        }
    }

    pub async fn tick(&mut self, now: DateTime<Utc>) {
        let mut errors: Vec<String> = Vec::new();
        let (today, minute) = board::ny(now);
        // The day the board's change, references and scores measure for:
        // rolls at 20:00 ET with the overnight session.
        let bar_day = board::bar_day(today, minute);
        let now_ns = now.timestamp_nanos_opt().unwrap_or(0);

        // The phase: core-api's broker-backed clock, else the schedule.
        let phase_token = match self.core.session_phase().await {
            Ok(Some(p)) => p,
            other => {
                if let Err(e) = other {
                    errors.push(format!("session: {e}"));
                }
                use common::session::UsSessionPhase as P;
                match common::session::us_session_phase(now_ns) {
                    P::PreMarket => "pre_market",
                    P::Regular => "regular",
                    P::AfterHours => "after_hours",
                    P::Closed => "closed",
                }
                .to_string()
            }
        };
        let phase = Phase::from_token(&phase_token);

        // Daily bars, once a trading day (and again until they arrive): at
        // New York midnight, and again at 20:00 ET for the session just
        // closed.
        let symbols = self.cfg.all_symbols();
        if self.bars_day != Some(bar_day) {
            match self
                .alpaca
                .daily_bars_many(&symbols, board::BARS, today)
                .await
            {
                Ok(b) => {
                    self.bars = b;
                    self.bars_day = Some(bar_day);
                    let missing: Vec<&String> = symbols
                        .iter()
                        .filter(|s| !self.bars.contains_key(*s))
                        .collect();
                    if !missing.is_empty() {
                        tracing::warn!(?missing, "index-watch: no daily bars for some names");
                    }
                }
                Err(e) => errors.push(format!("bars: {e}")),
            }
        }

        // The fund's trend chart, once a New York day (and again until it
        // arrives). Shown on /watch, never scored (DECISIONS 45).
        let fund = self.cfg.funds.first().cloned();
        if let Some(fund) = fund.as_ref().filter(|_| self.trend_day != Some(today)) {
            match self
                .alpaca
                .daily_bars_many(std::slice::from_ref(fund), board::TREND_BARS, today)
                .await
            {
                Ok(mut b) => {
                    self.trend_bars = b.remove(fund).unwrap_or_default();
                    self.trend_day = Some(today);
                }
                Err(e) => errors.push(format!("trend bars: {e}")),
            }
        }

        let snapshots: BTreeMap<String, Snapshot> = match self.alpaca.snapshots(&symbols).await {
            Ok(v) => v.into_iter().map(|s| (s.symbol.clone(), s)).collect(),
            Err(e) => {
                errors.push(format!("snapshots: {e}"));
                BTreeMap::new()
            }
        };

        let clock = Clock {
            now_ns,
            today,
            phase,
            session_elapsed: board::session_elapsed(minute),
        };
        // The market markers outside the sessions: Alpaca's overnight feed,
        // used for a marker only when its trade is fresher than the
        // platform feed's (Sunday 20:00 ET on; Saturday it is older).
        let overnight_market: BTreeMap<String, Snapshot> =
            if phase == Phase::Closed && self.cfg.gaps.overnight && !self.cfg.market.is_empty() {
                match self.alpaca.overnight_snapshots(&self.cfg.market).await {
                    Ok(v) => v.into_iter().map(|s| (s.symbol.clone(), s)).collect(),
                    Err(e) => {
                        errors.push(format!("overnight markers: {e}"));
                        BTreeMap::new()
                    }
                }
            } else {
                BTreeMap::new()
            };
        let mut events: Vec<NewWatchEvent> = Vec::new();
        let mut rows = Vec::with_capacity(symbols.len());
        let mut ticks: BTreeMap<String, crate::detect::Tick> = BTreeMap::new();
        for sym in &symbols {
            let role = self.cfg.role(sym);
            let flows_only = role != "constituent";
            let done = self
                .bars
                .get(sym)
                .map(|b| board::completed(b, bar_day))
                .unwrap_or_default();
            let reference: Option<Reference> = board::reference(&done);
            let mut snap = snapshots.get(sym);
            let mut from_overnight = false;
            if role == "market" {
                if let Some(o) = overnight_market.get(sym) {
                    if crate::board::fresher(Some(o), snap) {
                        snap = Some(o);
                        from_overnight = true;
                    }
                }
            }
            let (mut mw, mut m5, mut m15, mut rv) = (None, None, None, None);
            if let Some(t) = snap.and_then(|s| board::tick(s, bar_day)) {
                ticks.insert(sym.clone(), t.clone());
                let o = self.detector.observe(
                    &t,
                    reference.as_ref(),
                    false,
                    &clock,
                    &self.cfg.thresholds,
                );
                rv = o.rel_volume;
                if role == "market" {
                    // QQQ and SMH: shown, never alerted on.
                    mw = o.move_window_atr;
                    m5 = o.move_5m_atr;
                    m15 = o.move_15m_atr;
                } else if flows_only {
                    // SOXL and SOXS: their flows are read, their price never
                    // judged (operator 2026-11-30). Volume alerts only.
                    events.extend(o.events.into_iter().filter(|e| e.kind == kind::VOLUME));
                } else {
                    mw = o.move_window_atr;
                    m5 = o.move_5m_atr;
                    m15 = o.move_15m_atr;
                    events.extend(o.events);
                }
            }
            let mut row = board::row(sym, role, snap, &done, reference.as_ref(), mw, rv);
            row.move_5m_atr = m5;
            row.move_15m_atr = m15;
            if from_overnight {
                row.last_source = Some("overnight".into());
            }
            rows.push(row);
        }

        // The index composite, from the constituents at the index weights.
        let series = self.composite_series(bar_day);
        let index = self.index_facts(&rows, &ticks, &series, today);
        if let Some((tick, ix_ref, row)) = index.clone() {
            let mut row = row;
            if let Some(t) = tick {
                let o =
                    self.detector
                        .observe(&t, Some(&ix_ref), true, &clock, &self.cfg.thresholds);
                row.move_window_atr = o.move_window_atr;
                row.move_5m_atr = o.move_5m_atr;
                row.move_15m_atr = o.move_15m_atr;
                events.extend(o.events);
            }
            rows.insert(0, row);
        }

        match self
            .gap_tick(phase, today, minute, now_ns, &snapshots)
            .await
        {
            Ok(g) => events.extend(g),
            Err(e) => errors.push(format!("gaps: {e}")),
        }

        if !events.is_empty() {
            match self.core.post_events(&events).await {
                Ok(n) => {
                    metrics::counter!("index_watch_events_total").increment(n);
                    tracing::info!(posted = events.len(), new = n, "index-watch: events");
                }
                Err(e) => errors.push(format!("events: {e}")),
            }
        }

        // News, for the whole set in one call (not the market markers: an
        // ETF's tag would crowd the page with articles nobody reads here).
        let news_symbols: Vec<String> = symbols
            .iter()
            .filter(|s| self.watched.contains(*s))
            .cloned()
            .collect();
        let (since, until) = news::window(
            self.news_until,
            now,
            self.cfg.news_backfill_mins,
            self.cfg.news_overlap_mins,
        );
        match self
            .alpaca
            .news_for_symbols(&news_symbols, since, until, 200)
            .await
        {
            Ok(items) => {
                let mapped = news::map(&items, &self.watched);
                match self.core.post_news(&mapped).await {
                    Ok(n) => {
                        metrics::counter!("index_watch_news_total").increment(n);
                        if n > 0 {
                            tracing::info!(new = n, "index-watch: news");
                        }
                        self.news_until = Some(until);
                        self.last_news_poll_ns = Some(now_ns);
                    }
                    Err(e) => errors.push(format!("news post: {e}")),
                }
            }
            Err(e) => errors.push(format!("news: {e}")),
        }

        if let Err(e) = self.calendar_tick(today).await {
            errors.push(format!("market calendar: {e}"));
        }

        if let Err(e) = self.earnings_tick(today, now_ns).await {
            errors.push(format!("earnings: {e}"));
        }
        if let Err(e) = self.fundamentals_tick(today).await {
            errors.push(format!("fundamentals: {e}"));
        }
        if let Err(e) = self.earnings_history_tick(today).await {
            errors.push(format!("earnings history: {e}"));
        }

        if let Err(e) = self.short_volume_tick(today, minute).await {
            errors.push(format!("short volume: {e}"));
        }

        if self.cfg.desk.is_some() {
            if let Err(e) = self
                .desk_tick(&rows, &ticks, &series, phase, today, bar_day, now_ns)
                .await
            {
                errors.push(format!("desk: {e}"));
            }
        }

        let board = WatchBoard {
            as_of_ns: now_ns,
            session_phase: Some(phase_token),
            move_window_mins: self.cfg.thresholds.window_ns / 60_000_000_000,
            rows,
            weights: self.cfg.weights.clone(),
            market: self.cal().map(|c| c.market(today)),
            trend: board::trend(
                &self.trend_bars,
                fund.as_ref()
                    .and_then(|f| snapshots.get(f))
                    .and_then(|s| s.daily.as_ref()),
                today,
            ),
        };
        if !errors.is_empty() {
            metrics::counter!("index_watch_errors_total").increment(errors.len() as u64);
            tracing::warn!(?errors, "index-watch: tick had errors (retried next tick)");
        }
        let hb = WatchHeartbeat {
            last_tick_ns: now_ns,
            last_news_poll_ns: self.last_news_poll_ns,
            // Short kinds only: a vendor or core-api body never reaches the
            // board.
            last_error: errors
                .first()
                .map(|e| e.split(':').next().unwrap_or("error").to_string()),
        };
        if let Err(e) = self.core.put_board(&board, &hb).await {
            metrics::counter!("index_watch_errors_total").increment(1);
            tracing::warn!(error = %e, "index-watch: board not stored");
        }
    }

    /// Gaps outside regular hours, every `gaps.check_ns` (`gaps.rs`):
    /// pre-market and after-hours from the platform feed's snapshots
    /// already read this tick, the open (09:30–10:00) likewise, and the
    /// overnight session from Alpaca's overnight feed, one extra call per
    /// check. Not due, or regular hours past 10:00: nothing.
    async fn gap_tick(
        &mut self,
        phase: Phase,
        today: NaiveDate,
        minute: u32,
        now_ns: i64,
        regular: &BTreeMap<String, Snapshot>,
    ) -> anyhow::Result<Vec<NewWatchEvent>> {
        use crate::gaps::Window;
        let cfg = self.cfg.gaps.clone();
        if !self.gaps.due(now_ns, &cfg) {
            return Ok(Vec::new());
        }
        let window = match phase {
            Phase::PreMarket => Window::PreMarket,
            Phase::Regular if (9 * 60 + 30..10 * 60).contains(&minute) => Window::Open,
            Phase::AfterHours => Window::AfterHours,
            Phase::Closed if cfg.overnight => Window::Overnight,
            _ => return Ok(Vec::new()),
        };
        let overnight: BTreeMap<String, Snapshot>;
        let prices = if window == Window::Overnight {
            // Each name's fresher trade of the two overnight tapes: Alpaca's
            // overnight feed (the ATS) and, from 2026-12-06, the SIP's night
            // session (Nasdaq, NYSE Arca and others, 21:00–04:00 ET), which
            // the platform snapshots already read this tick carry. Neither
            // feed includes the other.
            let ats: BTreeMap<String, Snapshot> = self
                .alpaca
                .overnight_snapshots(&self.cfg.constituents)
                .await?
                .into_iter()
                .map(|s| (s.symbol.clone(), s))
                .collect();
            overnight = self
                .cfg
                .constituents
                .iter()
                .filter_map(|sym| {
                    let (a, r) = (ats.get(sym), regular.get(sym));
                    let pick = if board::fresher(r, a) { r } else { a };
                    pick.map(|s| (sym.clone(), s.clone()))
                })
                .collect();
            &overnight
        } else {
            regular
        };
        let session = crate::calendar::last_closed_session(self.cal(), today, minute);
        let readings = crate::gaps::readings(
            &self.cfg.constituents,
            &self.cfg.weights,
            prices,
            regular,
            &self.bars,
            session,
            window,
            now_ns,
            cfg.stale_ns,
        );
        let events = self.gaps.check(now_ns, &readings, &cfg);
        tracing::info!(
            window = ?window,
            close = %session,
            readings = readings.len(),
            alerts = events.len(),
            "index-watch: gap check"
        );
        Ok(events)
    }

    /// The broker's market calendar, once per New York day: 40 days back
    /// (the FINRA backfill) to 30 ahead (the earnings heads-ups and the next
    /// session). Unreadable, it is asked again next tick and the weekday rule
    /// stands meanwhile.
    async fn calendar_tick(&mut self, today: NaiveDate) -> anyhow::Result<()> {
        if matches!(&self.calendar, Some((d, Some(_))) if *d == today) {
            return Ok(());
        }
        let (from, to) = (
            today - chrono::Duration::days(40),
            today + chrono::Duration::days(30),
        );
        let days = self.core.market_calendar(from, to).await?;
        let read = days.map(|days| crate::calendar::Calendar { from, to, days });
        if read.is_none() {
            tracing::warn!("index-watch: market calendar unavailable; weekdays stand in");
        }
        self.calendar = Some((today, read));
        Ok(())
    }

    fn cal(&self) -> Option<&crate::calendar::Calendar> {
        self.calendar.as_ref().and_then(|(_, c)| c.as_ref())
    }

    /// The constituents' fundamentals (W11): every name once a New York
    /// day, `fundamentals_per_tick` names a tick so a tick never waits on 29
    /// reads. A name Finnhub fails stays queued for the next tick.
    async fn fundamentals_tick(&mut self, today: NaiveDate) -> anyhow::Result<()> {
        let Some(cfg) = self.cfg.earnings.clone() else {
            return Ok(());
        };
        if cfg.fundamentals_per_tick == 0 {
            return Ok(());
        }
        if self.fundamentals_day != Some(today) {
            self.fundamentals_day = Some(today);
            self.fundamentals_todo = self.cfg.constituents.clone();
        }
        if self.fundamentals_todo.is_empty() {
            return Ok(());
        }
        let finnhub = context_sources::finnhub::Finnhub::new(&cfg.finnhub);
        let take = cfg.fundamentals_per_tick.min(self.fundamentals_todo.len());
        let batch: Vec<String> = self.fundamentals_todo.drain(..take).collect();
        let mut rows = Vec::new();
        let mut failed = Vec::new();
        for sym in batch {
            match finnhub.basic_metrics(&sym).await {
                Ok(m) => rows.push(crate::fundamentals::map(&sym, today, m)),
                Err(e) => {
                    tracing::warn!(symbol = %sym, error = %e, "index-watch: fundamentals read failed");
                    failed.push(sym);
                }
            }
        }
        // Retried next tick, after the rest of the day's queue.
        self.fundamentals_todo.extend(failed);
        if !rows.is_empty() {
            let stored = match self.core.post_fundamentals(&rows).await {
                Ok(n) => n,
                Err(e) => {
                    // Nothing stored: the whole batch goes back on the queue.
                    self.fundamentals_todo
                        .extend(rows.iter().map(|r| r.symbol.clone()));
                    return Err(e.into());
                }
            };
            let with_pe = rows.iter().filter(|r| r.pe_ttm.is_some()).count();
            let with_growth = rows
                .iter()
                .filter(|r| r.revenue_growth_ttm_yoy.is_some())
                .count();
            let with_margin = rows.iter().filter(|r| r.gross_margin_ttm.is_some()).count();
            tracing::info!(
                stored,
                with_pe,
                with_growth,
                with_margin,
                left = self.fundamentals_todo.len(),
                "index-watch: fundamentals"
            );
        }
        Ok(())
    }

    /// Per-stock earnings history (operator 2026-12-16): once a New York
    /// day, `history_per_tick` names a tick, each name's own calendar
    /// (45 days back to 150 ahead: its next report, which the market-wide
    /// read's 21 days misses) and its EPS surprises. A name that fails goes
    /// to the back of the day's queue, as fundamentals do.
    async fn earnings_history_tick(&mut self, today: NaiveDate) -> anyhow::Result<()> {
        let Some(cfg) = self.cfg.earnings.clone() else {
            return Ok(());
        };
        if cfg.history_per_tick == 0 {
            return Ok(());
        }
        if self.history_day != Some(today) {
            self.history_day = Some(today);
            self.history_todo = self.cfg.constituents.clone();
        }
        if self.history_todo.is_empty() {
            return Ok(());
        }
        let finnhub = context_sources::finnhub::Finnhub::new(&cfg.finnhub);
        let take = cfg.history_per_tick.min(self.history_todo.len());
        let batch: Vec<String> = self.history_todo.drain(..take).collect();
        let (mut calendar, mut surprises, mut failed) = (Vec::new(), Vec::new(), Vec::new());
        for sym in batch {
            let cal = finnhub
                .earnings_for(
                    &sym,
                    today - chrono::Duration::days(45),
                    today + chrono::Duration::days(150),
                )
                .await;
            let eps = finnhub.eps_surprises(&sym).await;
            match (cal, eps) {
                (Ok(c), Ok(e)) => {
                    calendar.extend(crate::earnings::rows(&c, &self.cfg.weights));
                    surprises.extend(crate::earnings::surprise_rows(&e));
                }
                (c, e) => {
                    let err = c
                        .err()
                        .map(|e| e.to_string())
                        .or(e.err().map(|e| e.to_string()));
                    tracing::warn!(symbol = %sym, error = ?err, "index-watch: earnings history read failed");
                    failed.push(sym);
                }
            }
        }
        self.history_todo.extend(failed);
        let stored = if calendar.is_empty() {
            0
        } else {
            self.core.post_earnings(&calendar).await?
        };
        let stored_eps = if surprises.is_empty() {
            0
        } else {
            self.core.post_eps_surprises(&surprises).await?
        };
        tracing::info!(
            calendar = calendar.len(),
            stored,
            surprises = surprises.len(),
            stored_eps,
            left = self.history_todo.len(),
            "index-watch: earnings history"
        );
        Ok(())
    }

    /// The constituents' earnings: read Finnhub's calendar from a week back
    /// to three weeks ahead every `refresh_mins`, store the index's names,
    /// and raise each report's heads-up (core-api dedupes them).
    async fn earnings_tick(&mut self, today: NaiveDate, now_ns: i64) -> anyhow::Result<()> {
        use context_sources::EarningsSource;
        let Some(cfg) = self.cfg.earnings.clone() else {
            return Ok(());
        };
        let due = self
            .earnings_read_ns
            .is_none_or(|t| now_ns - t >= cfg.refresh_mins * 60_000_000_000);
        if !due {
            return Ok(());
        }
        let finnhub = context_sources::finnhub::Finnhub::new(&cfg.finnhub);
        let events = finnhub
            .earnings(
                today - chrono::Duration::days(7),
                today + chrono::Duration::days(21),
            )
            .await
            .map_err(|e| anyhow::anyhow!("calendar: {e}"))?;
        let rows = crate::earnings::rows(&events, &self.cfg.weights);
        let stored = self.core.post_earnings(&rows).await?;
        let heads = crate::earnings::heads_up(
            &rows,
            &self.cfg.weights,
            today,
            crate::calendar::next_session(self.cal(), today),
            now_ns,
            cfg.notify_weight,
        );
        let results = crate::earnings::results(
            &rows,
            &self.cfg.weights,
            today,
            crate::calendar::prev_session(self.cal(), today),
            now_ns,
            cfg.notify_weight,
        );
        let events: Vec<_> = heads.iter().chain(&results).cloned().collect();
        let new = if events.is_empty() {
            0
        } else {
            self.core.post_events(&events).await?
        };
        tracing::info!(
            rows = rows.len(),
            stored,
            heads_up = heads.len(),
            results = results.len(),
            new,
            "index-watch: earnings"
        );
        self.earnings_rows = Some(rows.clone());
        self.earnings_read_ns = Some(now_ns);
        Ok(())
    }

    /// FINRA's short-sale volume (operator 2026-11-30): a few files a tick,
    /// today's once it is due, the backfill from what core-api lacks.
    async fn short_volume_tick(&mut self, today: NaiveDate, minute: u32) -> anyhow::Result<()> {
        let Some(cfg) = self.cfg.short_volume.clone() else {
            return Ok(());
        };
        if self.short_held.is_none() {
            let held = self.core.short_volume_days(cfg.backfill_days + 5).await?;
            self.short_held = Some(held.into_iter().collect());
        }
        let held = self.short_held.clone().unwrap_or_default();
        let wanted =
            crate::shorts::wanted(today, minute, &cfg, &held, &self.short_missing, self.cal());
        for day in wanted {
            match crate::shorts::fetch(&self.finra, &cfg, day, &self.watched).await {
                Ok(rows) => {
                    let n = self.core.post_short_volume(&rows).await?;
                    tracing::info!(%day, rows = rows.len(), stored = n, "index-watch: short volume");
                    if let Some(h) = self.short_held.as_mut() {
                        h.insert(day);
                    }
                }
                // No file: a holiday, or today's not posted yet (asked again
                // next tick; a past day is not asked again).
                Err(crate::shorts::FetchError::Missing(d)) => {
                    if d < today {
                        self.short_missing.insert(d);
                    }
                }
                Err(e) => anyhow::bail!("{day}: {e}"),
            }
        }
        Ok(())
    }

    /// The desk on the watch (DECISIONS 45): scores, the stance and its
    /// recommendation when it changes, and the grades now owed. Skipped
    /// whole when an input cannot be read: a stance from half the facts is
    /// worse than none this tick.
    /// The composite's completed sessions from the constituents' bars.
    fn composite_series(&self, today: NaiveDate) -> Vec<composite::Session> {
        let done: BTreeMap<&str, Vec<&DailyBar>> = self
            .cfg
            .constituents
            .iter()
            .filter_map(|s| {
                self.bars
                    .get(s)
                    .map(|b| (s.as_str(), board::completed(b, today)))
            })
            .collect();
        composite::daily(&done, &self.cfg.weights)
    }

    /// The composite's live tick, its reference facts, and its board row.
    #[allow(clippy::type_complexity)]
    fn index_facts(
        &self,
        rows: &[contracts::watch::BoardRow],
        ticks: &BTreeMap<String, crate::detect::Tick>,
        series: &[composite::Session],
        today: NaiveDate,
    ) -> Option<(
        Option<crate::detect::Tick>,
        Reference,
        contracts::watch::BoardRow,
    )> {
        let last_close = series.last()?.bar.close;
        let ohlc: Vec<indicators::Ohlc> = series.iter().map(|s| s.bar).collect();
        let atr = indicators::atr(&ohlc, board::ATR_PERIOD)?;
        let changes: BTreeMap<String, Decimal> = rows
            .iter()
            .filter(|r| r.role == "constituent")
            .filter_map(|r| r.change_pct.map(|c| (r.symbol.clone(), c)))
            .collect();
        let chg = composite::live_change_pct(&changes, &self.cfg.weights);
        let level =
            chg.map(|c| (last_close * (Decimal::ONE + c / Decimal::ONE_HUNDRED)).round_dp(4));
        // The composite "trades" when its latest constituent did.
        let latest = self
            .cfg
            .constituents
            .iter()
            .filter_map(|s| ticks.get(s))
            .max_by_key(|t| t.at_ns);
        let tick = match (level, latest) {
            (Some(price), Some(t)) => Some(crate::detect::Tick {
                symbol: composite::SYMBOL.into(),
                price,
                at_ns: t.at_ns,
                at_date: t.at_date,
                at_minute: t.at_minute,
                day_volume: None,
            }),
            _ => None,
        };
        let closes: Vec<Decimal> = series.iter().map(|s| s.bar.close).collect();
        let back = |n: usize| closes.len().checked_sub(n).map(|i| closes[i]);
        let pct = |from: Option<Decimal>| match (from, level) {
            (Some(f), Some(l)) if !f.is_zero() => {
                Some(((l - f) / f * Decimal::ONE_HUNDRED).round_dp(2))
            }
            _ => None,
        };
        let _ = today;
        let row = contracts::watch::BoardRow {
            symbol: composite::SYMBOL.into(),
            role: "composite".into(),
            last: level,
            last_trade_ns: latest.map(|t| t.at_ns),
            prev_close: Some(last_close.round_dp(4)),
            change_pct: chg.map(|c| c.round_dp(2)),
            change_5d_pct: pct(back(5)),
            change_20d_pct: pct(back(20)),
            atr14: Some(atr.round_dp(4)),
            atr_pct: Some((atr / last_close * Decimal::ONE_HUNDRED).round_dp(2)),
            move_window_atr: None,
            move_5m_atr: None,
            move_15m_atr: None,
            last_source: None,
            rel_volume: None,
            closes: closes
                .iter()
                .rev()
                .take(20)
                .rev()
                .map(|c| c.round_dp(2))
                .collect(),
        };
        Some((
            tick,
            Reference {
                atr,
                ref_close: last_close,
                avg_volume20: None,
            },
            row,
        ))
    }

    /// The desk on the watch (DECISIONS 45): scores, the stance and its
    /// recommendation when it changes, and the grades now owed. Every input
    /// is the constituents or the composite built from them; SOXL's price
    /// rides along for reference only. Skipped whole when an input cannot be
    /// read: a stance from half the facts is worse than none this tick.
    #[allow(clippy::too_many_arguments)]
    async fn desk_tick(
        &mut self,
        rows: &[contracts::watch::BoardRow],
        ticks: &BTreeMap<String, crate::detect::Tick>,
        series: &[composite::Session],
        phase: Phase,
        today: NaiveDate,
        bar_day: NaiveDate,
        now_ns: i64,
    ) -> Result<(), String> {
        let Some(desk) = self.cfg.desk.clone() else {
            return Ok(());
        };
        if self.tracker.is_none() {
            let last = self
                .core
                .last_rules_action()
                .await
                .map_err(|e| e.to_string())?;
            self.tracker = Some(StanceTracker::seeded(last));
        }
        let events = self.core.recent_events().await.map_err(|e| e.to_string())?;
        let news = self.core.recent_news().await.map_err(|e| e.to_string())?;

        let dones: BTreeMap<&str, Vec<&DailyBar>> = rows
            .iter()
            .map(|r| {
                let done = self
                    .bars
                    .get(&r.symbol)
                    .map(|b| board::completed(b, bar_day))
                    .unwrap_or_default();
                (r.symbol.as_str(), done)
            })
            .collect();
        let weights = &self.cfg.weights;
        let names: Vec<NameFacts> = rows
            .iter()
            .filter(|r| r.role == "constituent")
            .map(|r| NameFacts {
                row: r,
                done: dones
                    .get(r.symbol.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
                weight: weights.get(&r.symbol).copied().unwrap_or_default(),
            })
            .collect();
        let index_row = rows.iter().find(|r| r.role == "composite");
        let index = index_row.map(|r| IndexFacts {
            last: r.last,
            change_pct: r.change_pct,
            series,
        });

        let direction = scores::direction(&names, index.as_ref());
        let earnings = self
            .earnings_rows
            .as_ref()
            .map(|rows| scores::EarningsFacts {
                rows,
                weights: &self.cfg.weights,
                next_session: crate::calendar::next_session(self.cal(), today),
            });
        let risk = scores::risk(
            index.as_ref(),
            &names,
            &events,
            earnings.as_ref(),
            phase,
            today,
            now_ns,
        );
        let mood = scores::mood(&news, now_ns);
        let stance = scores::stance(direction.as_ref(), &risk, desk.strong);
        let why = scores::why(stance, direction.as_ref(), &risk);
        let fund_row = rows.iter().find(|r| r.role == "fund");
        let soxl_last = fund_row.and_then(|r| r.last);
        let s = DeskScores {
            as_of_ns: now_ns,
            direction: direction.clone(),
            risk: risk.clone(),
            mood,
            stance: stance.into(),
            why: why.clone(),
            soxl_last,
        };
        self.core.post_scores(&s).await.map_err(|e| e.to_string())?;

        let announce = self
            .tracker
            .as_mut()
            .and_then(|t| t.observe(stance, desk.persist_ticks));
        if let (Some(action), Some(price)) = (announce, soxl_last) {
            let (pro, con) = scores::evidence(&action, direction.as_ref(), &risk);
            let constituent_prices: BTreeMap<String, Decimal> = self
                .cfg
                .constituents
                .iter()
                .filter_map(|c| ticks.get(c).map(|t| (c.clone(), t.price)))
                .collect();
            let rec = NewRecommendation {
                dedupe_key: format!("rules:{action}:{}", now_ns / 60_000_000_000),
                source: contracts::watch::source::RULES.into(),
                action: action.clone(),
                horizon: scores::DIRECTION_HORIZON.into(),
                why,
                evidence_for: pro,
                evidence_against: con,
                invalidation: scores::invalidation(&action, desk.strong),
                issued_at_ns: now_ns,
                expires_at_ns: None,
                soxl_price: price,
                scores: serde_json::to_value(&s).ok(),
                model: None,
                constituent_weights: self
                    .cfg
                    .weights
                    .iter()
                    .filter(|(k, _)| constituent_prices.contains_key(*k))
                    .map(|(k, v)| (k.clone(), *v))
                    .collect(),
                constituent_prices,
                version: Some(scores::RULES_VERSION),
            };
            match self.core.post_recommendation(&rec).await {
                Ok(_) => tracing::info!(%action, "index-watch: recommendation"),
                Err(e) => {
                    // Announce it again next tick rather than lose it.
                    self.tracker = None;
                    return Err(e.to_string());
                }
            }
        }

        // Grades now owed.
        let fund = self.cfg.funds.first().cloned().unwrap_or_default();
        let mut closes: BTreeMap<String, BTreeMap<NaiveDate, Decimal>> = BTreeMap::new();
        for (sym, done) in &dones {
            closes.insert(
                sym.to_string(),
                done.iter().map(|b| (b.session, b.close)).collect(),
            );
        }
        let sessions: Vec<NaiveDate> = series.iter().map(|s| s.session).collect();
        let live: BTreeMap<String, (i64, Decimal)> = ticks
            .iter()
            .map(|(k, t)| (k.clone(), (t.at_ns, t.price)))
            .collect();
        let prices = crate::grade::Prices {
            sessions: &sessions,
            closes: &closes,
            live: &live,
            constituents: &self.cfg.constituents,
            fund: &fund,
        };
        let open = self.core.open_grades().await.map_err(|e| e.to_string())?;
        for o in &open {
            for g in crate::grade::due(o, &prices, now_ns) {
                self.core
                    .post_grade(o.id, &g)
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
}
