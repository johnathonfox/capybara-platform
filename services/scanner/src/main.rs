//! The scan loop.
//!
//! `loop { pass; sleep }`, mirroring
//! `services/agent-runner/src/factory/schedule.rs` and
//! `services/strategy-controller`. A pass failure is logged, metered and
//! retried next interval — never fatal. A scanner that dies because the vendor
//! blinked stops scanning silently, which is worse than a gap in the board.

use chrono::{NaiveDate, Utc};
use chrono_tz::America::New_York;

use scanner::config::{Credentials, ScannerConfig};
use scanner::facts::read_facts;
use scanner::publish::{publish, ScanDocument};
use scanner::rank::{apply_adv20, apply_window_volume, rank, row_from, traded_since};
use scanner::universe::{batches, scannable, Universe};
use scanner::vendor::{volume_spans, DataClient, TradingClient};
use scanner::SessionHours;

fn describe_metrics() {
    metrics::describe_counter!(
        "scanner_passes_total",
        "scan passes that completed and published a board"
    );
    metrics::describe_counter!(
        "scanner_errors_total",
        "scan passes that failed (retried next interval)"
    );
    metrics::describe_counter!(
        "scanner_snapshot_requests_total",
        "snapshot batch requests issued to the vendor"
    );
    metrics::describe_counter!(
        "scanner_batch_failures_total",
        "snapshot batches that failed; their symbols are missing from that board"
    );
    metrics::describe_gauge!(
        "scanner_universe_symbols",
        "symbols in the scannable universe"
    );
    metrics::describe_gauge!(
        "scanner_rows_ranked",
        "rows on the last published board, per window"
    );
    metrics::describe_gauge!(
        "scanner_unrankable",
        "symbols on the window's last pass that could not be ranked there"
    );
    metrics::describe_gauge!(
        "scanner_last_publish_unix",
        "unix seconds of the window's last publish; stops advancing if the loop stalls"
    );
}

/// Today's date in Eastern — the calendar the US equity session runs on.
fn today_et() -> NaiveDate {
    Utc::now().with_timezone(&New_York).date_naive()
}

struct Runner {
    cfg: ScannerConfig,
    data: DataClient,
    trading: TradingClient,
    redis: redis::aio::MultiplexedConnection,
    /// Both caches are keyed by ET date so they refresh once a day without a
    /// separate timer, and a date rollover invalidates them for free.
    universe: Option<(NaiveDate, Universe)>,
    session: Option<(NaiveDate, Option<SessionHours>)>,
}

impl Runner {
    async fn session_hours(&mut self, today: NaiveDate) -> anyhow::Result<Option<SessionHours>> {
        if let Some((d, v)) = self.session {
            if d == today {
                return Ok(v);
            }
        }
        let v = self.trading.session_hours(today).await?;
        self.session = Some((today, v));
        tracing::info!(date = %today, hours = ?v, "resolved session calendar");
        Ok(v)
    }

    async fn universe(&mut self, today: NaiveDate) -> anyhow::Result<Universe> {
        if let Some((d, u)) = &self.universe {
            if *d == today {
                return Ok(u.clone());
            }
        }
        let assets = self.trading.assets().await?;
        let universe = scannable(&assets);
        let dropped = universe.dropped;
        tracing::info!(
            returned = assets.len(),
            scannable = universe.symbols.len(),
            dropped_warrants = dropped.warrant,
            dropped_units = dropped.unit,
            dropped_rights = dropped.right,
            dropped_grammar = dropped.grammar,
            "refreshed scannable universe"
        );
        metrics::gauge!("scanner_universe_symbols").set(universe.symbols.len() as f64);
        metrics::gauge!("scanner_universe_dropped_non_equity").set(dropped.total() as f64);
        self.universe = Some((today, universe.clone()));
        Ok(universe)
    }

    async fn pass(&mut self) -> anyhow::Result<()> {
        let now_ns = common::time::now_unix_ns();
        // The clock check is free and the calendar call is not, so this gates
        // the vendor request rather than the other way round — otherwise a
        // scanner idling eight hours a day would still poll the calendar.
        if !common::session::is_us_extended_hours(now_ns) {
            return Ok(());
        }
        let today = today_et();
        let Some(hours) = self.session_hours(today).await? else {
            return Ok(());
        };
        let Some(window) = scanner::should_scan(now_ns, Some(&hours)) else {
            return Ok(());
        };

        let universe = self.universe(today).await?;
        let mut facts = Vec::with_capacity(universe.symbols.len());
        let mut failed_batches = 0usize;
        for batch in batches(&universe.symbols, self.cfg.batch_size) {
            metrics::counter!("scanner_snapshot_requests_total").increment(1);
            match self.data.snapshots(&batch, today).await {
                Ok(mut f) => facts.append(&mut f),
                // Contained per batch: one refused request should cost its own
                // symbols, not the whole board. Counted so a board that is
                // quietly missing a slice of the universe says so.
                Err(e) => {
                    failed_batches += 1;
                    metrics::counter!("scanner_batch_failures_total").increment(1);
                    tracing::warn!(error = %e, symbols = batch.len(), "snapshot batch failed");
                }
            }
        }

        let scanned = facts.len();
        let opens = hours.opens(window);
        let rows: Vec<_> = facts
            .iter()
            .filter_map(|f| row_from(f, window, opens))
            .collect();
        let unrankable = scanned - rows.len();
        // The part of `unrankable` with no trade since the window opened, so
        // the log says how much of the count is that rather than missing data.
        let no_window_trade = facts.iter().filter(|f| !traded_since(f, opens)).count();
        let mut ranked = rank(rows, self.cfg.top_n);

        // The window's traded volume, for the rows that will actually be
        // shown. Not redundant with the snapshot: Alpaca's `dailyBar` stays on
        // YESTERDAY until the 09:30 open, and once rolled its volume is the
        // whole day from 04:00, never one window's. Asking only for the ranked
        // rows keeps it to one or two small requests where the universe would
        // paginate.
        //
        // Contained: a failure here costs the volume column, not the board.
        // The moves are already computed and are the reason anyone opened the
        // screen.
        let shown: Vec<String> = ranked.iter().map(|r| r.symbol.clone()).collect();
        let spans = volume_spans(today, &hours, window);
        match self.data.window_volumes(&shown, &spans).await {
            Ok(volumes) => {
                for row in ranked.iter_mut() {
                    if let Some(v) = volumes.get(&row.symbol) {
                        apply_window_volume(row, *v);
                    }
                }
            }
            Err(e) => tracing::warn!(
                error = %e,
                window = window.as_str(),
                "window volumes unavailable; publishing the board without a volume column"
            ),
        }

        // The same rows' 20-session average volume, from the nightly
        // universe facts (#226), for `vol_x_adv20` (#231). One HMGET on the
        // Redis the board is published to. Contained like the volumes: a
        // failure costs the ratio column, not the board.
        let facts_as_of = match read_facts(&mut self.redis, &shown).await {
            Ok(facts) => {
                for row in ranked.iter_mut() {
                    apply_adv20(row, facts.get(&row.symbol).and_then(|f| f.adv20));
                }
                facts.values().map(|f| f.as_of).min()
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    window = window.as_str(),
                    "universe facts unavailable; publishing the board without vol_x_adv20"
                );
                None
            }
        };
        let with_adv20 = ranked.iter().filter(|r| r.adv20.is_some()).count();

        let doc = ScanDocument {
            window,
            generated_at_ns: common::time::now_unix_ns(),
            feed: self.cfg.feed.clone(),
            full_tape: self.cfg.full_tape(),
            scanned,
            ranked: ranked.len(),
            unrankable,
            dropped_non_equity: universe.dropped.total(),
            facts_as_of,
            rows: ranked,
        };
        publish(&mut self.redis, &doc, self.cfg.ttl).await?;

        let label = window.as_str();
        metrics::gauge!("scanner_rows_ranked", "window" => label).set(doc.ranked as f64);
        metrics::gauge!("scanner_unrankable", "window" => label).set(unrankable as f64);
        metrics::gauge!("scanner_last_publish_unix", "window" => label)
            .set((doc.generated_at_ns / 1_000_000_000) as f64);
        metrics::counter!("scanner_passes_total", "window" => label).increment(1);
        tracing::info!(
            window = label,
            scanned,
            ranked = doc.ranked,
            unrankable,
            no_window_trade,
            failed_batches,
            with_adv20,
            facts_as_of = ?doc.facts_as_of,
            "published scan"
        );
        Ok(())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    describe_metrics();

    match (ScannerConfig::from_env(), Credentials::from_env()) {
        (Some(cfg), Some(creds)) => {
            if !cfg.full_tape() {
                // Loud, and every start. On the free IEX feed a pre-market
                // scan ranks ~0.65% of actual volume (measured 2026-08-18:
                // 3 AAPL pre-market bars against SIP's 320), so the board is
                // built on a rounding error of the tape. It still runs — the
                // published document carries `full_tape: false` so the UI can
                // say so — but nobody should learn this from a support call.
                tracing::warn!(
                    feed = %cfg.feed,
                    "ALPACA_DATA_FEED is not 'sip': pre-market coverage is a small \
                     fraction of real volume and this board will rank noise"
                );
            }
            let client = redis::Client::open(cfg.redis_url.clone())?;
            let redis = client.get_multiplexed_async_connection().await?;
            let mut runner = Runner {
                data: DataClient::new(&cfg, creds.clone())?,
                trading: TradingClient::new(&cfg, creds)?,
                redis,
                universe: None,
                session: None,
                cfg,
            };
            let interval = runner.cfg.interval;
            tracing::info!(
                ?interval,
                top_n = runner.cfg.top_n,
                batch_size = runner.cfg.batch_size,
                feed = %runner.cfg.feed,
                "scanner armed; scanning pre-market, regular and after-hours on session days, \
                 by the calendar's hours"
            );
            tokio::spawn(async move {
                loop {
                    if let Err(e) = runner.pass().await {
                        tracing::error!(error = %e, "scan pass failed; retrying next interval");
                        metrics::counter!("scanner_errors_total").increment(1);
                    }
                    tokio::time::sleep(interval).await;
                }
            });
        }
        (Some(_), None) => tracing::error!(
            "SCANNER_ENABLED=true but ALPACA_KEY_ID/ALPACA_SECRET_KEY are not both set; \
             scanner idle"
        ),
        (None, _) => tracing::info!("scanner disabled (SCANNER_ENABLED is not true)"),
    }

    common::run("scanner").await
}
