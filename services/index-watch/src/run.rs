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
use contracts::watch::{NewWatchEvent, WatchBoard, WatchHeartbeat};

use crate::board;
use crate::config::WatchConfig;
use crate::core_api::CoreApi;
use crate::detect::{Clock, Detector, Phase, Reference};
use crate::news;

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
}
