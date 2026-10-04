//! The scan and the context builder, end to end over fake sources fed from
//! the captured 2026-10-01 responses. No network: the vendor calls behind the
//! fakes are B3's (golden-tested there).

use std::collections::HashSet;
use std::sync::Mutex;

use chrono::{NaiveDate, NaiveTime, Utc};
use context_sources::fixtures as fx;
use context_sources::{
    DailyBar, DailyBarSource, EarningsEvent, EarningsSource, FailureKind, GroupedDailySource,
    MacroObservation, MacroSource, Movers, MoversSource, NewsItem, NewsSource, ReportTime,
    Snapshot, SnapshotSource, SourceError, SourceResult, TextLimits, Vendor,
};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use idea_scout::config::{ContextConfig, ScanConfig};
use idea_scout::context::{self, Gathered};
use idea_scout::scan;

const LIMITS: TextLimits = TextLimits {
    headline_chars: 200,
    summary_chars: 600,
};

fn session() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 10, 1).unwrap()
}

fn scan_cfg() -> ScanConfig {
    ScanConfig {
        run_at_et: NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
        top_n: 5,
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
    }
}

fn ctx_cfg() -> ContextConfig {
    ContextConfig {
        poll: std::time::Duration::from_secs(30),
        claim_limit: 5,
        news_limit: 8,
        macro_series: vec!["DFF".into(), "DGS10".into()],
        macro_observations: 5,
    }
}

/// The 1.3 MB grouped fixture, decoded once per test binary.
fn grouped_today() -> Vec<DailyBar> {
    static CACHE: std::sync::OnceLock<Vec<DailyBar>> = std::sync::OnceLock::new();
    CACHE.get_or_init(fx::grouped_daily).clone()
}

fn nvda_bars() -> Vec<DailyBar> {
    fx::nvda_daily_bars()
}

/// Serves the real 2026-10-01 grouped bars for the session and, for the day
/// before, the same rows with close set to the day's open, so "change %"
/// is the intraday move. Records which dates were asked for.
struct FakeGrouped {
    asked: Mutex<Vec<NaiveDate>>,
}

impl GroupedDailySource for FakeGrouped {
    async fn grouped_daily(&self, day: NaiveDate) -> SourceResult<Vec<DailyBar>> {
        self.asked.lock().unwrap().push(day);
        let today = grouped_today();
        Ok(if day == session() {
            today
        } else if day == session().pred_opt().unwrap() {
            today
                .into_iter()
                .map(|mut b| {
                    b.close = b.open;
                    b
                })
                .collect()
        } else {
            Vec::new()
        })
    }
}

struct FakeAlpaca;

impl MoversSource for FakeAlpaca {
    async fn movers(&self, _top: u32) -> SourceResult<Movers> {
        Ok(fx::movers())
    }
}

/// Every symbol gets NVDA's real 80 bars, relabeled: enough to run the
/// screener and the volume floor; the ranking is not the point here.
impl DailyBarSource for FakeAlpaca {
    async fn daily_bars(&self, symbol: &str, _limit: u32) -> SourceResult<Vec<DailyBar>> {
        Ok(nvda_bars()
            .into_iter()
            .map(|mut b| {
                b.symbol = symbol.to_string();
                b
            })
            .collect())
    }
}

/// No quotes: the spread filter fails open, as in v1.
impl SnapshotSource for FakeAlpaca {
    async fn snapshots(&self, _symbols: &[String]) -> SourceResult<Vec<Snapshot>> {
        Ok(Vec::new())
    }
}

/// One article for everyone except `QUIET`-listed names.
struct FakeNews(HashSet<String>);

impl NewsSource for FakeNews {
    async fn news(
        &self,
        symbol: &str,
        _since: chrono::DateTime<Utc>,
        _limit: u32,
    ) -> SourceResult<Vec<NewsItem>> {
        if self.0.contains(symbol) {
            return Ok(Vec::new());
        }
        Ok(vec![NewsItem {
            vendor: Vendor::Alpaca,
            publisher: None,
            headline: "x".into(),
            summary: None,
            url: None,
            published_at: Utc::now(),
            symbols: vec![symbol.into()],
        }])
    }
}

struct FakeEarnings(Vec<EarningsEvent>);

impl EarningsSource for FakeEarnings {
    async fn earnings(&self, _f: NaiveDate, _t: NaiveDate) -> SourceResult<Vec<EarningsEvent>> {
        Ok(self.0.clone())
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
    }
}

#[tokio::test]
async fn scan_funnels_the_real_market_to_top_n() {
    let grouped = FakeGrouped {
        asked: Mutex::new(Vec::new()),
    };
    let movers = fx::movers();
    // Run once with nothing filtered to learn the ranked order...
    let open = scan::run(
        session(),
        Utc::now(),
        &HashSet::new(),
        &grouped,
        &FakeAlpaca,
        &FakeAlpaca,
        &FakeAlpaca,
        &FakeEarnings(vec![]),
        &FakeNews(HashSet::new()),
        &scan_cfg(),
    )
    .await
    .unwrap();
    assert_eq!(open.universe, 12_583);
    assert_eq!(open.candidates.len(), 5);
    assert!(open
        .candidates
        .windows(2)
        .all(|w| w[0].rank_score >= w[1].rank_score));
    // Asked for the session, then walked back to find the previous one.
    assert_eq!(
        grouped.asked.lock().unwrap()[..2],
        [session(), session().pred_opt().unwrap()]
    );

    // ...then hold the first, put the second in an earnings blackout and
    // starve the third of news. All three must drop, each for its reason.
    let syms: Vec<String> = open.candidates.iter().map(|c| c.symbol.clone()).collect();
    let held: HashSet<String> = [syms[0].clone()].into();
    let monday = NaiveDate::from_ymd_opt(2026, 10, 5).unwrap(); // 2 trading days out
    let filtered = scan::run(
        session(),
        Utc::now(),
        &held,
        &grouped,
        &FakeAlpaca,
        &FakeAlpaca,
        &FakeAlpaca,
        &FakeEarnings(vec![earnings_on(&syms[1], monday)]),
        &FakeNews([syms[2].clone()].into()),
        &scan_cfg(),
    )
    .await
    .unwrap();
    let got: HashSet<&str> = filtered
        .candidates
        .iter()
        .map(|c| c.symbol.as_str())
        .collect();
    assert_eq!(filtered.candidates.len(), 5);
    for s in &syms[..3] {
        assert!(!got.contains(s.as_str()), "{s} should have been filtered");
    }
    assert_eq!(filtered.dropped["held"], 1);
    assert_eq!(filtered.dropped["earnings_blackout"], 1);
    assert_eq!(filtered.dropped["no_recent_news"], 1);
    assert!(filtered.dropped["price_below_floor"] > 0);

    // Every top mover that cleared the price floor outranks every non-mover.
    let mover_syms: HashSet<&str> = movers
        .gainers
        .iter()
        .chain(&movers.losers)
        .map(|m| m.symbol.as_str())
        .collect();
    let first_non_mover = open
        .candidates
        .iter()
        .position(|c| !mover_syms.contains(c.symbol.as_str()));
    if let Some(i) = first_non_mover {
        assert!(open.candidates[i..]
            .iter()
            .all(|c| !mover_syms.contains(c.symbol.as_str())));
    }
    // Rank facts carry decimals as strings and say what the score is not.
    let facts = &open.candidates[0].rank_facts;
    assert!(facts["signals"]["rsi_14"].is_string());
    assert!(facts["note"]
        .as_str()
        .unwrap()
        .contains("no predictive power"));
}

#[tokio::test]
async fn no_session_means_no_scan() {
    struct Empty;
    impl GroupedDailySource for Empty {
        async fn grouped_daily(&self, _d: NaiveDate) -> SourceResult<Vec<DailyBar>> {
            Ok(Vec::new())
        }
    }
    let r = scan::run(
        NaiveDate::from_ymd_opt(2026, 10, 3).unwrap(), // a Saturday
        Utc::now(),
        &HashSet::new(),
        &Empty,
        &FakeAlpaca,
        &FakeAlpaca,
        &FakeAlpaca,
        &FakeEarnings(vec![]),
        &FakeNews(HashSet::new()),
        &scan_cfg(),
    )
    .await;
    assert!(matches!(r, Err(scan::ScanError::NoSession(_))));
}

#[tokio::test]
async fn a_premarket_run_walks_back_to_the_latest_session() {
    // Run as of a Sunday (a Monday premarket scan): the scan must find the
    // latest session with data, the fixture's Thursday, and post it as such.
    let grouped = FakeGrouped {
        asked: Mutex::new(Vec::new()),
    };
    let sunday = NaiveDate::from_ymd_opt(2026, 10, 4).unwrap();
    let r = scan::run(
        sunday,
        Utc::now(),
        &HashSet::new(),
        &grouped,
        &FakeAlpaca,
        &FakeAlpaca,
        &FakeAlpaca,
        &FakeEarnings(vec![]),
        &FakeNews(HashSet::new()),
        &scan_cfg(),
    )
    .await
    .unwrap();
    assert_eq!(r.scan_date, session());
    assert_eq!(r.candidates.len(), 5);
    let asked = grouped.asked.lock().unwrap();
    assert_eq!(
        asked[..4],
        [
            sunday,
            sunday.pred_opt().unwrap(),
            session().succ_opt().unwrap(),
            session()
        ]
    );
}

fn nvda_gathered() -> Gathered {
    Gathered {
        symbol: "NVDA".into(),
        today: session(),
        snapshot: Ok(fx::snapshots().into_iter().find(|s| s.symbol == "NVDA")),
        bars: Ok(nvda_bars()),
        asset: Ok(fx::asset("NVDA")),
        earnings: Ok(fx::earnings_calendar()),
        news: Ok(fx::nvda_news(LIMITS)),
        profile: fx::nvda_profile(),
    }
}

#[test]
fn nvda_context_from_real_responses() {
    let g = nvda_gathered();
    let ctx = context::build(&g, &scan_cfg()).unwrap();
    assert_eq!(ctx.as_of_session, session());
    // Last trade from the snapshot, not the daily close.
    assert_eq!(ctx.facts.reference_px, Some(dec!(231.492)));
    assert_eq!(ctx.facts.shortable, Some(true));
    assert_eq!(ctx.facts.atr14, idea_scout::screener::atr_14(&nvda_bars()));
    assert!(ctx.facts.atr14.unwrap() > Decimal::ZERO);
    // NVDA does not report in the captured 14-day calendar.
    assert_eq!(ctx.facts.earnings_in_days, None);
    let p = &ctx.payload;
    assert_eq!(p["symbol"], "NVDA");
    assert_eq!(p["daily_bars"].as_array().unwrap().len(), 80);
    assert_eq!(p["news_untrusted"].as_array().unwrap().len(), 8);
    assert_eq!(p["profile"]["industry"], "Semiconductors");
    assert!(ctx
        .source_status
        .as_object()
        .unwrap()
        .values()
        .all(|v| v == "ok"));
    // Well under core-api's 512 KiB context limit.
    assert!(serde_json::to_vec(&ctx.payload).unwrap().len() < 100 * 1024);
}

#[test]
fn context_failure_paths() {
    // A symbol reporting tomorrow: earnings_in_days = 1.
    let mut g = nvda_gathered();
    g.earnings = Ok(vec![earnings_on(
        "NVDA",
        NaiveDate::from_ymd_opt(2026, 10, 2).unwrap(),
    )]);
    assert_eq!(
        context::build(&g, &scan_cfg())
            .unwrap()
            .facts
            .earnings_in_days,
        Some(1)
    );

    // Optional sources failing: context still stored, status says why.
    let mut g = nvda_gathered();
    g.profile = Err(SourceError {
        vendor: Vendor::Finnhub,
        kind: FailureKind::Refused,
        status: Some(403),
        message: "premium".into(),
    });
    g.snapshot = Err(SourceError {
        vendor: Vendor::Alpaca,
        kind: FailureKind::Upstream,
        status: Some(502),
        message: "bad gateway".into(),
    });
    let ctx = context::build(&g, &scan_cfg()).unwrap();
    assert_eq!(ctx.source_status["profile"]["kind"], "refused");
    // Without a snapshot the reference falls back to the last daily close.
    assert_eq!(ctx.facts.reference_px, Some(dec!(230.86)));

    // Not tradable at the broker: fail, and do not retry.
    let mut g = nvda_gathered();
    if let Ok(a) = &mut g.asset {
        a.tradable = false;
    }
    let f = context::build(&g, &scan_cfg()).unwrap_err();
    assert!(!f.retryable);

    // Bars down: fail, retry later.
    let mut g = nvda_gathered();
    g.bars = Err(SourceError {
        vendor: Vendor::Alpaca,
        kind: FailureKind::Upstream,
        status: None,
        message: "timeout".into(),
    });
    assert!(context::build(&g, &scan_cfg()).unwrap_err().retryable);
}

#[tokio::test]
async fn macro_snapshot_records_each_series() {
    struct FakeFred;
    impl MacroSource for FakeFred {
        async fn observations(&self, series: &str, _l: u32) -> SourceResult<Vec<MacroObservation>> {
            if series == "DGS10" {
                return Err(SourceError {
                    vendor: Vendor::Fred,
                    kind: FailureKind::RateLimited,
                    status: Some(429),
                    message: "slow down".into(),
                });
            }
            fx::fred(series)
        }
    }
    let (payload, status) = context::gather_macro(&FakeFred, &ctx_cfg()).await;
    assert_eq!(payload["DFF"][0]["value"], "3.88");
    assert!(payload.get("DGS10").is_none());
    assert_eq!(status["DFF"], "ok");
    assert_eq!(status["DGS10"]["kind"], "rate_limited");
}
