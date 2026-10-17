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
use scanner::publish::{publish, ScanDocument};
use scanner::rank::{apply_session_volume, rank, row_from};
use scanner::universe::{batches, scannable, Universe};
use scanner::vendor::{DataClient, TradingClient};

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
    metrics::describe_gauge!("scanner_rows_ranked", "rows on the last published board");
    metrics::describe_gauge!(
        "scanner_unrankable",
        "symbols on the last pass with no last trade or no reference close"
    );
    metrics::describe_gauge!(
        "scanner_last_publish_unix",
        "unix seconds of the last successful publish; stops advancing if the loop stalls"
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
    trading_day: Option<(NaiveDate, bool)>,
}

impl Runner {
    async fn is_trading_day(&mut self, today: NaiveDate) -> anyhow::Result<bool> {
        if let Some((d, v)) = self.trading_day {
            if d == today {
                return Ok(v);
            }
        }
        let v = self.trading.is_trading_day(today).await?;
        self.trading_day = Some((today, v));
        tracing::info!(date = %today, trading_day = v, "resolved session calendar");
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
        // The window check is free and the calendar call is not, so this gates
        // the vendor request rather than the other way round — otherwise a
        // scanner idling twenty hours a day would still poll the calendar.
        if !common::session::is_us_pre_market(now_ns) {
            return Ok(());
        }
        let today = today_et();
        if !scanner::should_scan(now_ns, self.is_trading_day(today).await?) {
            return Ok(());
        }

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
        let rows: Vec<_> = facts.iter().filter_map(row_from).collect();
        let unrankable = scanned - rows.len();
        let mut ranked = rank(rows, self.cfg.top_n);

        // Today's traded volume, for the rows that will actually be shown.
        // This second request is not redundant with the snapshot: Alpaca's
        // `dailyBar` stays on YESTERDAY until the 09:30 open, so for the whole
        // window this scanner runs in there is no session volume in a snapshot
        // at all. Asking only for the ranked rows keeps it to one small
        // request (300 symbols, ~19KB) where the universe would paginate.
        //
        // Contained: a failure here costs the volume column, not the board.
        // The gaps are already computed and are the reason anyone opened the
        // screen.
        let shown: Vec<String> = ranked.iter().map(|r| r.symbol.clone()).collect();
        match self.data.session_volumes(&shown, today).await {
            Ok(volumes) => {
                for row in ranked.iter_mut() {
                    if let Some(v) = volumes.get(&row.symbol) {
                        apply_session_volume(row, *v);
                    }
                }
            }
            Err(e) => tracing::warn!(
                error = %e,
                "session volumes unavailable; publishing the board without a volume column"
            ),
        }

        let doc = ScanDocument {
            generated_at_ns: common::time::now_unix_ns(),
            feed: self.cfg.feed.clone(),
            full_tape: self.cfg.full_tape(),
            scanned,
            ranked: ranked.len(),
            unrankable,
            dropped_non_equity: universe.dropped.total(),
            rows: ranked,
        };
        publish(&mut self.redis, &doc, self.cfg.ttl).await?;

        metrics::gauge!("scanner_rows_ranked").set(doc.ranked as f64);
        metrics::gauge!("scanner_unrankable").set(unrankable as f64);
        metrics::gauge!("scanner_last_publish_unix")
            .set((doc.generated_at_ns / 1_000_000_000) as f64);
        metrics::counter!("scanner_passes_total").increment(1);
        tracing::info!(
            scanned,
            ranked = doc.ranked,
            unrankable,
            failed_batches,
            "published pre-market scan"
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
                trading_day: None,
                cfg,
            };
            let interval = runner.cfg.interval;
            tracing::info!(
                ?interval,
                top_n = runner.cfg.top_n,
                batch_size = runner.cfg.batch_size,
                feed = %runner.cfg.feed,
                "scanner armed; scanning 04:00-09:30 ET on session days"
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
