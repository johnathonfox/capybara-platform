//! The scan loop.
//!
//! `loop { pass; sleep }`, mirroring
//! `services/agent-runner/src/factory/schedule.rs` and
//! `services/strategy-controller`. A pass failure is logged, metered and
//! retried next interval — never fatal. A scanner that dies because the vendor
//! blinked stops scanning silently, which is worse than a gap in the board.

use std::collections::{HashMap, HashSet};

use chrono::{NaiveDate, Utc};
use chrono_tz::America::New_York;

use contracts::scan::{self, ScanSpec};
use scanner::config::{Credentials, MassiveKey, MassiveSnapshotConfig, ScannerConfig};
use scanner::facts::read_facts;
use scanner::massive::{self, check_real_time, MassiveClient};
use scanner::publish::{publish, FactsSource, ScanDocument, SpecInfo};
use scanner::rank::{
    apply_adv20, apply_profile, apply_splits, apply_window_volume, rank, row_from, traded_since,
    SnapshotFacts, Split,
};
use scanner::universe::{batches, scannable, Universe};
use scanner::vendor::{volume_spans, DataClient, TradingClient};
use scanner::{SessionHours, Window};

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
        "scanner_split_read_failures_total",
        "reads of today's splits that failed; split symbols kept their unadjusted close that pass"
    );
    metrics::describe_counter!(
        "scanner_batch_failures_total",
        "snapshot batches that failed; their symbols are missing from that board"
    );
    metrics::describe_counter!(
        "scanner_massive_refused_total",
        "passes where the armed Massive snapshot was not used (delayed, no trades, or an error); \
         the pass read Alpaca instead"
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

/// Alpaca's snapshots for `symbols`, in batches, and how many batches failed.
///
/// Contained per batch: one refused request should cost its own symbols, not
/// the whole board. Counted so a board that is quietly missing a slice of the
/// universe says so.
async fn alpaca_facts(
    data: &mut DataClient,
    symbols: &[String],
    batch_size: usize,
    today: NaiveDate,
) -> (Vec<SnapshotFacts>, usize) {
    let mut facts = Vec::with_capacity(symbols.len());
    let mut failed_batches = 0usize;
    for batch in batches(symbols, batch_size) {
        metrics::counter!("scanner_snapshot_requests_total").increment(1);
        match data.snapshots(&batch, today).await {
            Ok(mut f) => facts.append(&mut f),
            Err(e) => {
                failed_batches += 1;
                metrics::counter!("scanner_batch_failures_total").increment(1);
                tracing::warn!(error = %e, symbols = batch.len(), "snapshot batch failed");
            }
        }
    }
    (facts, failed_batches)
}

/// One pass's snapshot facts, kept apart by vendor because their reference
/// sessions differ on a split's ex-date: Massive's are already on today's
/// share basis, Alpaca's are not (`scanner::massive`).
struct PassFacts {
    massive: Vec<SnapshotFacts>,
    alpaca: Vec<SnapshotFacts>,
    failed_batches: usize,
    source: FactsSource,
}

/// Today's date in Eastern — the calendar the US equity session runs on.
fn today_et() -> NaiveDate {
    Utc::now().with_timezone(&New_York).date_naive()
}

struct Runner {
    cfg: ScannerConfig,
    data: DataClient,
    trading: TradingClient,
    /// Massive's all-tickers snapshot (#228), only where
    /// `SCANNER_MASSIVE_SNAPSHOT=true` and a key is set.
    massive: Option<MassiveClient>,
    /// The halts feed (#233): its URL and a plain HTTP client, when armed.
    halts: Option<(String, reqwest::Client)>,
    redis: redis::aio::MultiplexedConnection,
    /// Both caches are keyed by ET date so they refresh once a day without a
    /// separate timer, and a date rollover invalidates them for free.
    universe: Option<(NaiveDate, Universe)>,
    session: Option<(NaiveDate, Option<SessionHours>)>,
    /// Today's splits (F-41), keyed by date AND window: each window's first
    /// pass reads them again, so a split the vendor lists after 04:00 ET is
    /// picked up by the open at the latest.
    splits: Option<(NaiveDate, Window, HashMap<String, Split>)>,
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

    /// Today's splits, by symbol. A failed read is contained, like the
    /// volumes: it is logged and counted, the last map read today (or none)
    /// stands in, and the next pass reads again. The rows it would have
    /// adjusted then keep the vendor's unadjusted close for that pass.
    async fn splits(&mut self, today: NaiveDate, window: Window) -> HashMap<String, Split> {
        if let Some((d, w, m)) = &self.splits {
            if *d == today && *w == window {
                return m.clone();
            }
        }
        match self.data.splits(today).await {
            Ok(m) => {
                tracing::info!(date = %today, window = window.as_str(), splits = m.len(), "read today's splits");
                self.splits = Some((today, window, m.clone()));
                m
            }
            Err(e) => {
                metrics::counter!("scanner_split_read_failures_total").increment(1);
                tracing::warn!(error = %e, "today's splits unavailable; split symbols keep their unadjusted close");
                match &self.splits {
                    Some((d, _, m)) if *d == today => m.clone(),
                    _ => HashMap::new(),
                }
            }
        }
    }

    /// The pass's facts: from Massive's snapshot where it is armed and real
    /// time, with Alpaca for any symbol it did not name, else from Alpaca
    /// alone. A refused or failed Massive call costs nothing but itself.
    async fn facts(&mut self, symbols: &[String], today: NaiveDate) -> PassFacts {
        if let Some(m) = &self.massive {
            let refused = match m.snapshot().await {
                // Aged against the clock as the body arrives, not the pass's
                // start: the universe may have been refreshed in between.
                Ok(snaps) => match check_real_time(&snaps, Utc::now(), m.max_age) {
                    Ok(()) => {
                        let wanted: HashSet<&str> = symbols.iter().map(String::as_str).collect();
                        let from_massive = massive::facts(snaps, &wanted, today);
                        let named: HashSet<&str> =
                            from_massive.iter().map(|f| f.symbol.as_str()).collect();
                        let rest: Vec<String> = symbols
                            .iter()
                            .filter(|s| !named.contains(s.as_str()))
                            .cloned()
                            .collect();
                        let (alpaca, failed_batches) =
                            alpaca_facts(&mut self.data, &rest, self.cfg.batch_size, today).await;
                        return PassFacts {
                            massive: from_massive,
                            alpaca,
                            failed_batches,
                            source: FactsSource::Massive,
                        };
                    }
                    Err(r) => {
                        tracing::warn!(reason = %r, "Massive snapshot not real time; this pass reads Alpaca");
                        r.reason()
                    }
                },
                Err(e) => {
                    tracing::warn!(error = %e, "Massive snapshot failed; this pass reads Alpaca");
                    "error"
                }
            };
            metrics::counter!("scanner_massive_refused_total", "reason" => refused).increment(1);
        }
        let (alpaca, failed_batches) =
            alpaca_facts(&mut self.data, symbols, self.cfg.batch_size, today).await;
        PassFacts {
            massive: Vec::new(),
            alpaca,
            failed_batches,
            source: FactsSource::Alpaca,
        }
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
        let (Some(window), Some(now_min)) = (
            scanner::should_scan(now_ns, Some(&hours)),
            scanner::et_minutes(now_ns),
        ) else {
            return Ok(());
        };

        let universe = self.universe(today).await?;
        let PassFacts {
            massive: mut from_massive,
            alpaca: mut facts,
            failed_batches,
            source,
        } = self.facts(&universe.symbols, today).await;
        let massive_named = from_massive.len();

        // F-41: a split's ex-date puts today's post-split prices against a
        // pre-split close. Put the reference session on today's basis first:
        // Alpaca's by scaling it, Massive's only by tagging it, since that
        // vendor has already scaled it (`scanner::massive`).
        let splits = self.splits(today, window).await;
        let split_adjusted = apply_splits(&mut facts, &mut from_massive, &splits);
        facts.append(&mut from_massive);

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
        let mut rows = rows;

        // Universe facts (#226) and halts (#233) for EVERY rankable row, not
        // only the shown ones: the spec boards (#229) filter on cap, sector
        // and halt across the whole universe. Facts are a few HMGETs on the
        // board's own Redis; halts are one GET joined in memory. Each is
        // contained: a failure costs its columns, and the document says so.
        let all: Vec<String> = rows.iter().map(|r| r.symbol.clone()).collect();
        let facts_as_of = match read_facts(&mut self.redis, &all).await {
            Ok(facts) => {
                for row in rows.iter_mut() {
                    let fact = facts.get(&row.symbol);
                    apply_adv20(row, fact.and_then(|f| f.adv20));
                    apply_profile(row, fact);
                }
                facts.values().map(|f| f.as_of).min()
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    window = window.as_str(),
                    "universe facts unavailable; publishing without cap, sector or vol_x_adv20"
                );
                None
            }
        };
        let (halts_read_at_ns, halted_now) = match &self.halts {
            Some((url, client)) => match scanner::halts::fetch(client, url).await {
                Ok(halts) => {
                    let now = common::time::now_unix_ns();
                    for row in rows.iter_mut() {
                        row.halt = scanner::halts::view_for(&halts, &row.symbol, now);
                    }
                    (Some(now), Some(scanner::halts::halted_now(&halts, now)))
                }
                Err(e) => {
                    tracing::warn!(error = %e, window = window.as_str(), "halts feed unreadable; publishing without halts");
                    (None, None)
                }
            },
            None => (None, None),
        };

        // The window's traded volume, for a bounded set: the default board's
        // rows and each spec's leading candidates
        // (`scanner::specs::volume_candidates`). Not redundant with the
        // snapshot: Alpaca's `dailyBar` stays on YESTERDAY until the 09:30
        // open, and once rolled its volume is the whole day from 04:00, never
        // one window's. Rows outside the set keep no volume, so a spec's
        // volume predicate counts them unmeasured rather than passing or
        // failing them.
        //
        // Contained: a failure here costs the volume column, not the board.
        let specs: Vec<ScanSpec> = scan::presets()
            .into_iter()
            .filter(|s| s.runs_in(window.as_str()))
            .collect();
        let default_board: Vec<String> = rank(rows.clone(), self.cfg.top_n)
            .iter()
            .map(|r| r.symbol.clone())
            .collect();
        let wanted = scanner::specs::volume_candidates(&specs, &rows, &default_board);
        let spans = volume_spans(today, &hours, window, now_min);
        let mut volume_read = 0usize;
        for chunk in wanted.chunks(scanner::specs::VOLUME_CHUNK) {
            match self.data.window_volumes(chunk, &spans).await {
                Ok(volumes) => {
                    volume_read += chunk.len();
                    for row in rows.iter_mut() {
                        if let Some(v) = volumes.get(&row.symbol) {
                            apply_window_volume(row, *v);
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        window = window.as_str(),
                        "window volumes unavailable; publishing without them for the rest"
                    );
                    break;
                }
            }
        }
        let ranked = rank(rows.clone(), self.cfg.top_n);
        let with_adv20 = ranked.iter().filter(|r| r.adv20.is_some()).count();

        let doc = ScanDocument {
            window,
            generated_at_ns: common::time::now_unix_ns(),
            feed: self.cfg.feed.clone(),
            full_tape: self.cfg.full_tape(),
            facts_source: source,
            scanned,
            ranked: ranked.len(),
            unrankable,
            dropped_non_equity: universe.dropped.total(),
            facts_as_of,
            halts_read_at_ns,
            halted_now,
            spec: None,
            rows: ranked,
        };
        publish(&mut self.redis, &doc, self.cfg.ttl).await?;

        // One bounded board per spec (#229), cut from the same enriched rows.
        // A spec board that fails to publish is logged and skipped: the
        // default board above is already out.
        for spec in &specs {
            let out = scan::evaluate(spec, &rows);
            let spec_doc = ScanDocument {
                ranked: out.rows.len(),
                spec: Some(SpecInfo {
                    name: spec.name.clone(),
                    title: spec.title.clone(),
                    description: spec.description.clone(),
                    matched: out.matched,
                    unmeasured: out.unmeasured,
                    volume_read_for: volume_read,
                }),
                rows: out.rows,
                ..doc.clone()
            };
            if let Err(e) = publish(&mut self.redis, &spec_doc, self.cfg.ttl).await {
                tracing::warn!(error = %e, spec = %spec.name, "spec board not published");
            }
        }

        let label = window.as_str();
        metrics::gauge!("scanner_rows_ranked", "window" => label).set(doc.ranked as f64);
        metrics::gauge!("scanner_unrankable", "window" => label).set(unrankable as f64);
        metrics::gauge!("scanner_last_publish_unix", "window" => label)
            .set((doc.generated_at_ns / 1_000_000_000) as f64);
        metrics::counter!("scanner_passes_total", "window" => label).increment(1);
        tracing::info!(
            window = label,
            facts_source = source.as_str(),
            massive_named,
            scanned,
            ranked = doc.ranked,
            unrankable,
            no_window_trade,
            split_adjusted,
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
            let massive = match (MassiveSnapshotConfig::from_env(), MassiveKey::from_env()) {
                (Some(mcfg), Some(key)) => {
                    tracing::info!(
                        base = ?mcfg.base,
                        max_age = ?mcfg.max_age,
                        "Massive snapshot armed (#228): each pass reads it when real time, \
                         Alpaca otherwise"
                    );
                    Some(MassiveClient::new(&mcfg, key)?)
                }
                (Some(_), None) => {
                    tracing::error!(
                        "SCANNER_MASSIVE_SNAPSHOT=true but MASSIVE_API_KEY is not set; \
                         scanning from Alpaca alone"
                    );
                    None
                }
                (None, _) => None,
            };
            let client = redis::Client::open(cfg.redis_url.clone())?;
            let redis = client.get_multiplexed_async_connection().await?;
            let mut runner = Runner {
                data: DataClient::new(&cfg, creds.clone())?,
                trading: TradingClient::new(&cfg, creds)?,
                massive,
                halts: scanner::config::halts_url_from_env()
                    .map(|url| (url, reqwest::Client::new())),
                redis,
                universe: None,
                session: None,
                splits: None,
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
