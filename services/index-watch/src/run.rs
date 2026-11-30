//! The tick: `loop { tick; sleep }`, like idea-scout. A failed step is
//! logged, metered and written into the heartbeat, and the next tick tries
//! again; nothing here is fatal.
//!
//! One tick reads core-api's session phase, one snapshot call for every
//! watched name, the daily bars once per New York day, and one news call for
//! the whole set: three or four vendor requests every two minutes.

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, NaiveDate, Utc};
use context_sources::alpaca::Alpaca;
use context_sources::{DailyBar, MultiDailyBarSource, Snapshot, SnapshotSource};
use contracts::watch::{DeskScores, NewRecommendation, NewWatchEvent, WatchBoard, WatchHeartbeat};

use crate::board;
use crate::config::WatchConfig;
use crate::core_api::CoreApi;
use crate::detect::{Clock, Detector, Phase, Reference};
use crate::news;
use crate::scores::{self, NameFacts, StanceTracker};

pub struct Watch {
    pub cfg: WatchConfig,
    pub core: CoreApi,
    pub alpaca: Alpaca,
    detector: Detector,
    bars: BTreeMap<String, Vec<DailyBar>>,
    bars_day: Option<NaiveDate>,
    news_until: Option<DateTime<Utc>>,
    last_news_poll_ns: Option<i64>,
    watched: HashSet<String>,
    /// The desk's stance tracker, seeded from core-api on the first desk
    /// tick (DECISIONS 45).
    tracker: Option<StanceTracker>,
}

impl Watch {
    pub fn new(cfg: WatchConfig, core: CoreApi, alpaca: Alpaca) -> Self {
        let watched = cfg.all_symbols().into_iter().collect();
        Self {
            cfg,
            core,
            alpaca,
            detector: Detector::new(),
            bars: BTreeMap::new(),
            bars_day: None,
            news_until: None,
            last_news_poll_ns: None,
            watched,
            tracker: None,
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

        // Daily bars, once a New York day (and again until they arrive).
        let symbols = self.cfg.all_symbols();
        if self.bars_day != Some(today) {
            match self
                .alpaca
                .daily_bars_many(&symbols, board::BARS, today)
                .await
            {
                Ok(b) => {
                    self.bars = b;
                    self.bars_day = Some(today);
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
        let mut events: Vec<NewWatchEvent> = Vec::new();
        let mut rows = Vec::with_capacity(symbols.len());
        let mut ticks: BTreeMap<String, crate::detect::Tick> = BTreeMap::new();
        for sym in &symbols {
            let is_fund = self.cfg.is_fund(sym);
            let done = self
                .bars
                .get(sym)
                .map(|b| board::completed(b, today))
                .unwrap_or_default();
            let reference: Option<Reference> = board::reference(&done);
            let snap = snapshots.get(sym);
            let (mut mw, mut rv) = (None, None);
            if let Some(t) = snap.and_then(|s| board::tick(s, today)) {
                ticks.insert(sym.clone(), t.clone());
                let o = self.detector.observe(
                    &t,
                    reference.as_ref(),
                    is_fund,
                    &clock,
                    &self.cfg.thresholds,
                );
                mw = o.move_window_atr;
                rv = o.rel_volume;
                events.extend(o.events);
            }
            rows.push(board::row(
                sym,
                is_fund,
                snap,
                &done,
                reference.as_ref(),
                mw,
                rv,
            ));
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

        // News, for the whole set in one call.
        let (since, until) = news::window(
            self.news_until,
            now,
            self.cfg.news_backfill_mins,
            self.cfg.news_overlap_mins,
        );
        match self
            .alpaca
            .news_for_symbols(&symbols, since, until, 200)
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

        if self.cfg.desk.is_some() {
            if let Err(e) = self.desk_tick(&rows, &ticks, phase, today, now_ns).await {
                errors.push(format!("desk: {e}"));
            }
        }

        let board = WatchBoard {
            as_of_ns: now_ns,
            session_phase: Some(phase_token),
            move_window_mins: self.cfg.thresholds.window_ns / 60_000_000_000,
            rows,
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

    /// The desk on the watch (DECISIONS 45): scores, the stance and its
    /// recommendation when it changes, and the grades now owed. Skipped
    /// whole when an input cannot be read: a stance from half the facts is
    /// worse than none this tick.
    async fn desk_tick(
        &mut self,
        rows: &[contracts::watch::BoardRow],
        ticks: &BTreeMap<String, crate::detect::Tick>,
        phase: Phase,
        today: NaiveDate,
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
                    .map(|b| board::completed(b, today))
                    .unwrap_or_default();
                (r.symbol.as_str(), done)
            })
            .collect();
        fn facts<'a>(
            r: &'a contracts::watch::BoardRow,
            dones: &'a BTreeMap<&str, Vec<&'a DailyBar>>,
        ) -> NameFacts<'a> {
            NameFacts {
                row: r,
                done: dones
                    .get(r.symbol.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
            }
        }
        let names: Vec<NameFacts> = rows
            .iter()
            .filter(|r| r.role == "constituent")
            .map(|r| facts(r, &dones))
            .collect();
        let soxl_row = rows.iter().find(|r| r.role == "fund");
        let soxl = soxl_row.map(|r| facts(r, &dones));

        let direction = scores::direction(&names, soxl.as_ref());
        let risk = scores::risk(soxl.as_ref(), &names, &events, phase, today, now_ns);
        let mood = scores::mood(&news, now_ns);
        let stance = scores::stance(direction.as_ref(), &risk, desk.strong);
        let why = scores::why(stance, direction.as_ref(), &risk);
        let soxl_last = soxl_row.and_then(|r| r.last);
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
            };
            match self.core.post_recommendation(&rec).await {
                Ok(_) => tracing::info!(%action, %price, "index-watch: recommendation"),
                Err(e) => {
                    // Announce it again next tick rather than lose it.
                    self.tracker = None;
                    return Err(e.to_string());
                }
            }
        }

        // Grades now owed.
        let soxl_sym = soxl_row.map(|r| r.symbol.clone()).unwrap_or_default();
        let soxl_done = dones.get(soxl_sym.as_str()).cloned().unwrap_or_default();
        let open = self.core.open_grades().await.map_err(|e| e.to_string())?;
        for o in &open {
            for g in crate::grade::due(o, &soxl_done, ticks.get(&soxl_sym), now_ns) {
                self.core
                    .post_grade(o.id, &g)
                    .await
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
}
