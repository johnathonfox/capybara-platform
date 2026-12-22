//! The scan and the context builder, end to end over fake sources fed from
//! the captured 2026-10-01 responses. No network: the vendor calls behind the
//! fakes are B3's (golden-tested there).

use std::collections::HashSet;
use std::sync::Mutex;

use chrono::{DateTime, NaiveDate, NaiveTime, TimeZone, Utc};
use context_sources::fixtures as fx;
use context_sources::{
    AssetInfo, AssetSource, CompanyProfile, DailyBar, DailyBarSource, EarningsEvent,
    EarningsSource, FailureKind, GroupedDailySource, MacroObservation, MacroSource, Movers,
    MoversSource, NewsItem, NewsSentiment, NewsSource, ProfileSource, ReportTime, Snapshot,
    SnapshotSource, SourceError, SourceResult, TextLimits, Vendor,
};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use contracts::idea_ops::degraded;
use idea_scout::config::{ContextConfig, ScanConfig};
use idea_scout::context::{self, Gathered};
use idea_scout::core_api::CandidatesReq;
use idea_scout::scan;
use idea_scout::universe::Drops;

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
        funnel: idea_scout::config::Funnel::Movers,
        swing: idea_scout::config::SwingConfig::defaults(),
    }
}

fn ctx_cfg() -> ContextConfig {
    ContextConfig {
        poll: std::time::Duration::from_secs(30),
        claim_limit: 5,
        news_limit: 8,
        earnings_lookback_days: 5,
        report_news_limit: 20,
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
            sentiment: None,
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
        eps_actual: None,
        revenue_actual: None,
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
        pinned_now(),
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
        pinned_now(),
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
        pinned_now(),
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
        pinned_now(),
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

// The movers funnel's equality oracle (F-44 D, "The shape"). The flow test
// above pins counts and order; these pin the whole `CandidatesReq` the movers
// funnel posts, byte for byte, so the swing funnel can be built beside it
// with proof that `movers` did not move.
//
// The scenario is pinned rather than learned from a run: fixed symbols, a
// fixed `now`, the captured 2026-10-01 responses. Each pinned symbol below
// is reached by the funnel on that day's data and drops for its own reason.

/// Held: `held` at the shortlist. SSM is the session's top mover.
const HELD: [&str; 2] = ["SSM", "NVDA"];
/// No recent news: `no_recent_news` in the walk. NAMM is reached only when
/// the movers screener is down.
const QUIET: [&str; 2] = ["XRPNW", "NAMM"];
/// The bars vendor errors: `bars_unavailable` at rank. FHTX is shortlisted
/// only when the movers screener is down.
const BARS_DOWN: [&str; 2] = ["RPGL", "FHTX"];
/// Only the last four bars: `insufficient_history` at rank (movers down only).
const SHORT_HISTORY: [&str; 1] = ["AMOD"];
/// Reports two trading days after the session: `earnings_blackout`.
const BLACKOUT: &str = "RIBBU";
/// Quoted with SOXL's captured spread (8.4 bps) against the scenario's 5 bps
/// ceiling: `spread_too_wide`. Every other name gets NVDA's (1.3 bps).
const WIDE: [&str; 1] = ["COLA"];

/// 17:00 New York on the session: the configured run time.
fn pinned_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 1, 21, 0, 0).unwrap()
}

fn pinned_cfg() -> ScanConfig {
    ScanConfig {
        max_spread_bps: dec!(5),
        ..scan_cfg()
    }
}

fn upstream_down() -> SourceError {
    SourceError {
        vendor: Vendor::Alpaca,
        kind: FailureKind::Upstream,
        status: Some(503),
        message: "service unavailable".into(),
    }
}

/// `FakeAlpaca`'s bars (NVDA's, relabeled), but with the pinned failures.
struct PinnedBars;

impl DailyBarSource for PinnedBars {
    async fn daily_bars(&self, symbol: &str, limit: u32) -> SourceResult<Vec<DailyBar>> {
        if BARS_DOWN.contains(&symbol) {
            return Err(upstream_down());
        }
        let mut bars = FakeAlpaca.daily_bars(symbol, limit).await?;
        if SHORT_HISTORY.contains(&symbol) {
            bars.drain(..bars.len() - 4);
        }
        Ok(bars)
    }
}

/// The captured NVDA snapshot for every symbol asked, relabeled, and SOXL's
/// for `WIDE`. Both quotes are stamped after the close, which the movers
/// funnel's spread rule does not look at.
struct CapturedQuotes;

impl SnapshotSource for CapturedQuotes {
    async fn snapshots(&self, symbols: &[String]) -> SourceResult<Vec<Snapshot>> {
        let captured = fx::snapshots();
        let of = |s: &str| captured.iter().find(|x| x.symbol == s).unwrap().clone();
        Ok(symbols
            .iter()
            .map(|sym| {
                let mut s = of(if WIDE.contains(&sym.as_str()) {
                    "SOXL"
                } else {
                    "NVDA"
                });
                s.symbol = sym.clone();
                s
            })
            .collect())
    }
}

/// A vendor that is down: the scan's fail-open sources, all at once.
struct Down;

impl MoversSource for Down {
    async fn movers(&self, _top: u32) -> SourceResult<Movers> {
        Err(upstream_down())
    }
}

impl EarningsSource for Down {
    async fn earnings(&self, _f: NaiveDate, _t: NaiveDate) -> SourceResult<Vec<EarningsEvent>> {
        Err(upstream_down())
    }
}

impl SnapshotSource for Down {
    async fn snapshots(&self, _symbols: &[String]) -> SourceResult<Vec<Snapshot>> {
        Err(upstream_down())
    }
}

/// The captured earnings calendar (WCT reports on the 15th, outside the
/// blackout) plus `BLACKOUT` on Monday the 5th.
fn pinned_earnings() -> FakeEarnings {
    let mut calendar = fx::earnings_calendar();
    calendar.push(earnings_on(
        BLACKOUT,
        NaiveDate::from_ymd_opt(2026, 10, 5).unwrap(),
    ));
    FakeEarnings(calendar)
}

async fn pinned_scan(
    movers: &impl MoversSource,
    snaps: &impl SnapshotSource,
    earnings: &impl EarningsSource,
) -> CandidatesReq {
    let grouped = FakeGrouped {
        asked: Mutex::new(Vec::new()),
    };
    scan::run(
        session(),
        pinned_now(),
        &HELD.iter().map(|s| s.to_string()).collect(),
        &grouped,
        movers,
        &PinnedBars,
        snaps,
        earnings,
        &FakeNews(QUIET.iter().map(|s| s.to_string()).collect()),
        &pinned_cfg(),
    )
    .await
    .unwrap()
}

/// The one line the movers funnel added to each candidate after its
/// snapshots were committed: `rank_facts.funnel` (F-44 D slice 2, so a day's
/// ideas stay attributable after a flip to the swing funnel). Pretty-printed,
/// it is exactly this line, indented under `rank_facts` and never its last
/// key.
const FUNNEL_LINE: &str = "        \"funnel\": \"movers_v1\",";

/// Compares the request with its committed snapshot. The text is the same
/// `Serialize` impl `CoreApi::post_candidates` sends (reqwest's `.json` is
/// `serde_json::to_vec`); pretty-printing only adds whitespace, so a diff
/// reads line by line.
///
/// The snapshot files predate `rank_facts.funnel` and are never edited, so
/// exactly one [`FUNNEL_LINE`] per candidate is removed from the actual text
/// first (asserted: one per candidate, no more, no fewer); every other byte
/// must still match.
fn assert_matches_snapshot(file: &str, req: &CandidatesReq) {
    let path = format!("{}/tests/snapshots/{file}", env!("CARGO_MANIFEST_DIR"));
    let pretty = serde_json::to_string_pretty(req).unwrap() + "\n";
    let mut removed = 0;
    let mut actual = String::with_capacity(pretty.len());
    for line in pretty.split_inclusive('\n') {
        if line.trim_end_matches('\n') == FUNNEL_LINE {
            removed += 1;
        } else {
            actual.push_str(line);
        }
    }
    assert_eq!(
        removed,
        req.candidates.len(),
        "each movers candidate carries exactly one rank_facts.funnel line \
         ({FUNNEL_LINE:?}), the one key the funnel gained after \
         tests/snapshots/{file} was committed\n--- actual ---\n{pretty}--- end actual ---"
    );
    let expected = std::fs::read(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    assert!(
        actual.as_bytes() == expected.as_slice(),
        "tests/snapshots/{file} is the equality oracle for the movers funnel (F-44 D spec, \
         docs/superpowers/specs/2026-10-23-f44d-scout-swing-funnel-design.md). The \
         CandidatesReq this pinned scenario posts no longer matches it byte for byte, so \
         the movers funnel's output changed. If that change is intended, commit a NEW \
         snapshot file and name it in the PR; never edit or regenerate this one. (One \
         line per candidate, rank_facts.funnel = \"movers_v1\", is removed before the \
         comparison: the funnel gained that key after this file was committed, and the \
         file stays as it was.)\n\
         --- actual, without that line ---\n{actual}--- end actual ---"
    );
}

#[tokio::test]
async fn the_movers_funnel_posts_exactly_its_snapshot() {
    let req = pinned_scan(&FakeAlpaca, &CapturedQuotes, &pinned_earnings()).await;
    assert_matches_snapshot("movers_candidates_2026-10-01.json", &req);

    // What the scenario is built to exercise, so a snapshot that stops
    // covering a rule says which.
    for reason in [
        "not_equity_symbol",
        "price_below_floor",
        "below_shortlist",
        "bars_unavailable",
        "earnings_blackout",
        "no_recent_news",
        "spread_too_wide",
    ] {
        assert!(req.dropped.get(reason) > Some(&0), "no {reason} drop");
    }
    assert_eq!(req.dropped["held"], 2);
    assert_eq!(req.candidates.len(), 5);
    assert!(req
        .candidates
        .iter()
        .any(|c| c.rank_facts["next_earnings"].is_string()));
    assert!(req
        .candidates
        .iter()
        .all(|c| c.rank_facts["spread_bps"].is_string()));
}

#[tokio::test]
async fn the_movers_funnel_fails_open_exactly_as_its_snapshot() {
    let req = pinned_scan(&Down, &Down, &Down).await;
    assert_matches_snapshot("movers_candidates_degraded_2026-10-01.json", &req);

    for marker in [
        "movers_unavailable",
        "earnings_calendar_unavailable",
        "snapshots_unavailable",
    ] {
        assert_eq!(req.dropped.get(marker), Some(&1), "{marker}");
    }
    for reason in [
        "below_shortlist",
        "bars_unavailable",
        "insufficient_history",
        "no_recent_news",
    ] {
        assert!(req.dropped.get(reason) > Some(&0), "no {reason} drop");
    }
    assert_eq!(req.dropped["held"], 2);
    assert_eq!(req.candidates.len(), 5);
    assert!(req
        .candidates
        .iter()
        .all(|c| c.rank_facts["is_top_mover"] == false
            && c.rank_facts["spread_bps"].is_null()
            && c.rank_facts["next_earnings"].is_null()));
}

/// [`pinned_scan`]'s inputs through [`scan::run_with_ledger`].
async fn pinned_ledger(
    movers: &impl MoversSource,
    snaps: &impl SnapshotSource,
    earnings: &impl EarningsSource,
) -> (CandidatesReq, Drops) {
    let grouped = FakeGrouped {
        asked: Mutex::new(Vec::new()),
    };
    scan::run_with_ledger(
        session(),
        pinned_now(),
        &HELD.iter().map(|s| s.to_string()).collect(),
        &grouped,
        movers,
        &PinnedBars,
        snaps,
        earnings,
        &FakeNews(QUIET.iter().map(|s| s.to_string()).collect()),
        &pinned_cfg(),
    )
    .await
    .unwrap()
}

/// `run` posts `run_with_ledger`'s request byte for byte, and its counts
/// are the ledger's, on both pinned scenarios (so the snapshots above pin
/// the ledger's request too). The ledger names each drop's symbol, the
/// degraded markers none, and a candidate is never in it.
#[tokio::test]
async fn run_posts_the_ledgers_counts() {
    let check = |req: CandidatesReq, (with_ledger, drops): (CandidatesReq, Drops)| {
        assert_eq!(
            serde_json::to_vec(&req).unwrap(),
            serde_json::to_vec(&with_ledger).unwrap()
        );
        assert_eq!(&req.dropped, drops.counts());
        let markers: i64 = degraded::ALL.iter().map(|m| drops.count(m)).sum();
        let traced = i64::try_from(drops.trace().len()).unwrap();
        assert_eq!(traced + markers, drops.counts().values().sum::<i64>());
        for c in &req.candidates {
            assert!(drops.explain(&c.symbol).is_empty(), "{}", c.symbol);
        }
        for held in HELD {
            assert_eq!(drops.explain(held), ["held"]);
        }
        drops
    };
    let drops = check(
        pinned_scan(&FakeAlpaca, &CapturedQuotes, &pinned_earnings()).await,
        pinned_ledger(&FakeAlpaca, &CapturedQuotes, &pinned_earnings()).await,
    );
    assert_eq!(drops.explain(BLACKOUT), ["earnings_blackout"]);
    assert_eq!(drops.explain(WIDE[0]), ["spread_too_wide"]);
    let drops = check(
        pinned_scan(&Down, &Down, &Down).await,
        pinned_ledger(&Down, &Down, &Down).await,
    );
    assert_eq!(drops.count(degraded::MOVERS_UNAVAILABLE), 1);
    assert_eq!(drops.explain(SHORT_HISTORY[0]), ["insufficient_history"]);
}

/// Noon New York on the session: the context loop's clock in these tests.
fn context_now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 1, 16, 0, 0).unwrap()
}

fn nvda_gathered() -> Gathered {
    Gathered {
        symbol: "NVDA".into(),
        today: session(),
        now: context_now(),
        report_news: None,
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
    let ctx = context::build(&g, &scan_cfg(), &ctx_cfg()).unwrap();
    assert_eq!(ctx.as_of_session, session());
    // Last trade from the snapshot, not the daily close.
    assert_eq!(ctx.facts.reference_px, Some(dec!(231.492)));
    assert_eq!(ctx.facts.shortable, Some(true));
    assert_eq!(ctx.facts.atr14, idea_scout::screener::atr_14(&nvda_bars()));
    assert!(ctx.facts.atr14.unwrap() > Decimal::ZERO);
    // NVDA does not report in the captured 14-day calendar.
    assert_eq!(ctx.facts.earnings_in_days, None);
    let p = &ctx.payload;
    // ...and that is a checked answer: 14 calendar days from Thursday
    // 2026-10-01 is 10 trading days (operator 2026-12-14).
    assert_eq!(p["earnings"]["clear_trading_days"], 10);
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
fn a_failed_calendar_read_is_not_a_clear_window() {
    let mut g = nvda_gathered();
    g.earnings = Err(SourceError {
        vendor: Vendor::Finnhub,
        kind: FailureKind::Upstream,
        status: Some(502),
        message: "bad gateway".into(),
    });
    let ctx = context::build(&g, &scan_cfg(), &ctx_cfg()).unwrap();
    assert!(ctx.payload["earnings"]["clear_trading_days"].is_null());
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
        context::build(&g, &scan_cfg(), &ctx_cfg())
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
    let ctx = context::build(&g, &scan_cfg(), &ctx_cfg()).unwrap();
    assert_eq!(ctx.source_status["profile"]["kind"], "refused");
    // Without a snapshot the reference falls back to the last daily close.
    assert_eq!(ctx.facts.reference_px, Some(dec!(230.86)));

    // Not tradable at the broker: fail, and do not retry.
    let mut g = nvda_gathered();
    if let Ok(a) = &mut g.asset {
        a.tradable = false;
    }
    let f = context::build(&g, &scan_cfg(), &ctx_cfg()).unwrap_err();
    assert!(!f.retryable);

    // Bars down: fail, retry later.
    let mut g = nvda_gathered();
    g.bars = Err(SourceError {
        vendor: Vendor::Alpaca,
        kind: FailureKind::Upstream,
        status: None,
        message: "timeout".into(),
    });
    assert!(
        context::build(&g, &scan_cfg(), &ctx_cfg())
            .unwrap_err()
            .retryable
    );
}

/// A report on the session, before the open, with actuals: SOFI's 10-27
/// shape (operator 2026-10-28).
fn nvda_reported_today() -> EarningsEvent {
    EarningsEvent {
        time: ReportTime::BeforeOpen,
        eps_estimate: Some(dec!(0.80)),
        eps_actual: Some(dec!(0.92)),
        revenue_estimate: Some(dec!(1000)),
        revenue_actual: None,
        ..earnings_on("NVDA", session())
    }
}

fn labeled(sentiment: Option<NewsSentiment>) -> NewsItem {
    NewsItem {
        vendor: Vendor::Massive,
        publisher: None,
        headline: "x".into(),
        summary: None,
        url: None,
        published_at: context_now(),
        symbols: vec!["NVDA".into()],
        sentiment,
    }
}

#[test]
fn an_issued_report_is_a_past_catalyst_with_its_sentiment() {
    let mut g = nvda_gathered();
    g.earnings = Ok(vec![nvda_reported_today()]);
    g.report_news = Some(Ok(vec![
        labeled(Some(NewsSentiment::Positive)),
        labeled(Some(NewsSentiment::Positive)),
        labeled(Some(NewsSentiment::Negative)),
        labeled(None),
    ]));
    let ctx = context::build(&g, &scan_cfg(), &ctx_cfg()).unwrap();
    // Out at noon: not upcoming, and the calendar lists no later one.
    assert_eq!(ctx.facts.earnings_in_days, None);
    assert_eq!(ctx.facts.earnings_reported_days_ago, Some(0));
    let last = &ctx.payload["earnings"]["last_reported"];
    assert_eq!(last["trading_days_ago"], 0);
    assert_eq!(last["eps_surprise_pct"], "15.0");
    // No revenue actual: no surprise.
    assert!(last["revenue_surprise_pct"].is_null());
    assert_eq!(
        last["news_since_report"],
        serde_json::json!({"articles": 4, "positive": 2, "neutral": 0, "negative": 1, "unlabeled": 1})
    );
    assert_eq!(ctx.source_status["report_news"], "ok");
    // The fact reaches core-api; the absent one stays off the wire.
    let wire = serde_json::to_value(&ctx.facts).unwrap();
    assert_eq!(wire["earnings_reported_days_ago"], 0);
    assert!(nvda_context_wire_has_no_reported_fact());

    // Before the open the same report is still ahead: today, 0 days.
    let mut g = nvda_gathered();
    g.now = Utc.with_ymd_and_hms(2026, 10, 1, 12, 0, 0).unwrap();
    g.earnings = Ok(vec![EarningsEvent {
        eps_actual: None,
        ..nvda_reported_today()
    }]);
    let ctx = context::build(&g, &scan_cfg(), &ctx_cfg()).unwrap();
    assert_eq!(ctx.facts.earnings_in_days, Some(0));
    assert_eq!(ctx.facts.earnings_reported_days_ago, None);
    assert!(ctx.payload["earnings"]["last_reported"].is_null());
    assert!(ctx.source_status.get("report_news").is_none());

    // An after-close report dated today is out once the vendor has actuals.
    let mut g = nvda_gathered();
    g.earnings = Ok(vec![EarningsEvent {
        time: ReportTime::AfterClose,
        ..nvda_reported_today()
    }]);
    let ctx = context::build(&g, &scan_cfg(), &ctx_cfg()).unwrap();
    assert_eq!(ctx.facts.earnings_in_days, None);
    assert_eq!(ctx.facts.earnings_reported_days_ago, Some(0));

    // Older than the lookback: neither upcoming nor recent.
    let mut g = nvda_gathered();
    g.earnings = Ok(vec![earnings_on(
        "NVDA",
        NaiveDate::from_ymd_opt(2026, 9, 25).unwrap(),
    )]);
    let ctx = context::build(&g, &scan_cfg(), &ctx_cfg()).unwrap();
    assert_eq!(ctx.facts.earnings_in_days, None);
    assert_eq!(ctx.facts.earnings_reported_days_ago, None);

    // Report news down: the context is stored and says why.
    let mut g = nvda_gathered();
    g.earnings = Ok(vec![nvda_reported_today()]);
    g.report_news = Some(Err(upstream_down()));
    let ctx = context::build(&g, &scan_cfg(), &ctx_cfg()).unwrap();
    assert!(ctx.payload["earnings"]["last_reported"]["news_since_report"].is_null());
    assert_eq!(ctx.source_status["report_news"]["kind"], "upstream");
}

fn nvda_context_wire_has_no_reported_fact() -> bool {
    let ctx = context::build(&nvda_gathered(), &scan_cfg(), &ctx_cfg()).unwrap();
    serde_json::to_value(&ctx.facts)
        .unwrap()
        .get("earnings_reported_days_ago")
        .is_none()
}

#[test]
fn surprise_is_against_the_estimates_magnitude() {
    assert_eq!(
        context::surprise_pct(Some(dec!(0.92)), Some(dec!(0.80))),
        Some(dec!(15.0))
    );
    // A beat on a loss estimate is positive.
    assert_eq!(
        context::surprise_pct(Some(dec!(-0.10)), Some(dec!(-0.20))),
        Some(dec!(50.0))
    );
    assert_eq!(context::surprise_pct(Some(dec!(1)), Some(dec!(0))), None);
    assert_eq!(context::surprise_pct(None, Some(dec!(1))), None);
}

#[test]
fn report_news_starts_when_the_report_can_land() {
    let at = |time| {
        context::report_since(&EarningsEvent {
            time,
            ..nvda_reported_today()
        })
    };
    // 2026-10-01 is EDT (UTC-4).
    assert_eq!(
        at(ReportTime::BeforeOpen),
        Utc.with_ymd_and_hms(2026, 10, 1, 4, 0, 0).unwrap()
    );
    assert_eq!(
        at(ReportTime::Unknown),
        Utc.with_ymd_and_hms(2026, 10, 1, 4, 0, 0).unwrap()
    );
    assert_eq!(
        at(ReportTime::DuringMarket),
        Utc.with_ymd_and_hms(2026, 10, 1, 13, 30, 0).unwrap()
    );
    assert_eq!(
        at(ReportTime::AfterClose),
        Utc.with_ymd_and_hms(2026, 10, 1, 20, 0, 0).unwrap()
    );
}

/// The rest of NVDA's gather: asset and profile from the captures.
struct NvdaRest;

impl AssetSource for NvdaRest {
    async fn asset(&self, symbol: &str) -> SourceResult<AssetInfo> {
        Ok(fx::asset(symbol))
    }
}

impl ProfileSource for NvdaRest {
    async fn profile(&self, _symbol: &str) -> SourceResult<CompanyProfile> {
        fx::nvda_profile()
    }
}

/// Records each report-news call's `since` and answers labeled articles.
struct ReportNews(Mutex<Vec<DateTime<Utc>>>);

impl NewsSource for ReportNews {
    async fn news(
        &self,
        _symbol: &str,
        since: DateTime<Utc>,
        _limit: u32,
    ) -> SourceResult<Vec<NewsItem>> {
        self.0.lock().unwrap().push(since);
        Ok(vec![labeled(Some(NewsSentiment::Positive))])
    }
}

/// The calendar answers only the window it is asked for, as Finnhub does.
struct WindowedEarnings(Vec<EarningsEvent>);

impl EarningsSource for WindowedEarnings {
    async fn earnings(&self, from: NaiveDate, to: NaiveDate) -> SourceResult<Vec<EarningsEvent>> {
        Ok(self
            .0
            .iter()
            .filter(|e| from <= e.date && e.date <= to)
            .cloned()
            .collect())
    }
}

#[tokio::test]
async fn gather_reads_the_calendar_back_over_the_lookback() {
    // Monday 09-28 is 3 trading days before the session (Thursday 10-01),
    // inside the 5-day lookback; 09-24 is 7 days back, outside it.
    let reported = EarningsEvent {
        eps_actual: Some(dec!(1)),
        ..earnings_on("NVDA", NaiveDate::from_ymd_opt(2026, 9, 28).unwrap())
    };
    let stale = earnings_on("NVDA", NaiveDate::from_ymd_opt(2026, 9, 24).unwrap());
    let news: &'static ReportNews = Box::leak(Box::new(ReportNews(Mutex::new(Vec::new()))));
    let g = context::gather(
        "NVDA",
        session(),
        context_now(),
        &FakeAlpaca,
        &FakeAlpaca,
        &NvdaRest,
        &WindowedEarnings(vec![stale, reported]),
        &FakeNews(HashSet::new()),
        news,
        &NvdaRest,
        &scan_cfg(),
        &ctx_cfg(),
    )
    .await;
    let ctx = context::build(&g, &scan_cfg(), &ctx_cfg()).unwrap();
    assert_eq!(ctx.facts.earnings_reported_days_ago, Some(3));
    assert_eq!(ctx.facts.earnings_in_days, None);
    assert_eq!(
        ctx.payload["earnings"]["last_reported"]["event"]["date"],
        "2026-09-28"
    );
    // After the close, from 16:00 ET (EDT) on the report's date.
    assert_eq!(
        *news.0.lock().unwrap(),
        [Utc.with_ymd_and_hms(2026, 9, 28, 20, 0, 0).unwrap()]
    );
}

#[tokio::test]
async fn gather_reads_report_news_only_after_an_issued_report() {
    let gather = |earnings: Vec<EarningsEvent>, news: &'static ReportNews| async move {
        context::gather(
            "NVDA",
            session(),
            context_now(),
            &FakeAlpaca,
            &FakeAlpaca,
            &NvdaRest,
            &FakeEarnings(earnings),
            &FakeNews(HashSet::new()),
            news,
            &NvdaRest,
            &scan_cfg(),
            &ctx_cfg(),
        )
        .await
    };
    let news: &'static ReportNews = Box::leak(Box::new(ReportNews(Mutex::new(Vec::new()))));
    let g = gather(vec![nvda_reported_today()], news).await;
    assert_eq!(
        *news.0.lock().unwrap(),
        [Utc.with_ymd_and_hms(2026, 10, 1, 4, 0, 0).unwrap()]
    );
    let ctx = context::build(&g, &scan_cfg(), &ctx_cfg()).unwrap();
    assert_eq!(
        ctx.payload["earnings"]["last_reported"]["news_since_report"]["positive"],
        1
    );

    // Upcoming only: no call, no status key.
    let news: &'static ReportNews = Box::leak(Box::new(ReportNews(Mutex::new(Vec::new()))));
    let g = gather(
        vec![earnings_on(
            "NVDA",
            NaiveDate::from_ymd_opt(2026, 10, 2).unwrap(),
        )],
        news,
    )
    .await;
    assert!(news.0.lock().unwrap().is_empty());
    assert!(g.report_news.is_none());
}

async fn scan_with(earnings: Vec<EarningsEvent>) -> CandidatesReq {
    let grouped = FakeGrouped {
        asked: Mutex::new(Vec::new()),
    };
    scan::run(
        session(),
        pinned_now(),
        &HashSet::new(),
        &grouped,
        &FakeAlpaca,
        &FakeAlpaca,
        &FakeAlpaca,
        &FakeEarnings(earnings),
        &FakeNews(HashSet::new()),
        &scan_cfg(),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn the_blackout_skips_a_report_already_out() {
    // On one scan clock (17:00 ET on the session), the second symbol reports
    // on the session before the open (out) or after the close (still ahead).
    let open = scan_with(vec![]).await;
    let second = open.candidates[1].symbol.clone();
    let out = EarningsEvent {
        time: ReportTime::BeforeOpen,
        ..earnings_on(&second, session())
    };
    let r = scan_with(vec![out]).await;
    assert!(r.candidates.iter().any(|c| c.symbol == second));
    assert!(!r.dropped.contains_key("earnings_blackout"));
    let r = scan_with(vec![earnings_on(&second, session())]).await;
    assert!(!r.candidates.iter().any(|c| c.symbol == second));
    assert_eq!(r.dropped["earnings_blackout"], 1);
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
