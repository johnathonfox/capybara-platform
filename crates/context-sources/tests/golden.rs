//! Golden tests: real vendor responses captured on 2026-10-01, Massive's
//! reference endpoints on 2026-10-17, and Alpaca's corporate actions and
//! multi-symbol bars on 2026-10-23 (see `fixtures/PROVENANCE.md`), decoded with each vendor client's own model
//! types, then mapped. This proves both halves against wire truth: the
//! client's models decode the real body (exactly, no f64), and our mapping
//! reads the right fields. Fixtures are never edited; the expected values below
//! are read off the captured files.

use std::collections::HashMap;
use std::str::FromStr;

use chrono::{NaiveDate, TimeZone, Utc};
use context_sources as cs;
use context_sources::{
    CorporateAction, CorporateActionKind, DailyBar, NewsItem, ReportTime, TextLimits, Vendor,
};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::de::DeserializeOwned;
use serde::Deserialize;

fn fixture<T: DeserializeOwned>(path: &str) -> T {
    let full = format!("{}/tests/fixtures/{path}", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(&full).unwrap_or_else(|e| panic!("read {full}: {e}"));
    serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("decode {path}: {e}"))
}

/// Massive wraps list results as `{"results": [...]}`; the client unwraps that
/// internally, so the test does the same.
#[derive(Deserialize)]
struct Results<T> {
    results: Vec<T>,
}

/// A single-object answer (ticker details) is wrapped the same way.
#[derive(Deserialize)]
struct One<T> {
    results: T,
}

const LIMITS: TextLimits = TextLimits {
    headline_chars: 60,
    summary_chars: 100,
};

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).unwrap()
}

// ---------------- Alpaca ----------------

#[test]
fn alpaca_movers() {
    let raw: alpaca_rs_client::data::models::Movers = fixture("alpaca/movers.json");
    let m = cs::alpaca::map_movers(&raw);
    assert_eq!((m.gainers.len(), m.losers.len()), (20, 20));
    assert_eq!(m.gainers[0].symbol, "VEEAW");
    assert_eq!(m.gainers[0].price, dec!(0.034));
    assert_eq!(m.gainers[0].percent_change, dec!(155.64));
    let ctva = &m.losers[0];
    assert_eq!(
        (
            ctva.symbol.as_str(),
            ctva.price,
            ctva.change,
            ctva.percent_change
        ),
        ("CTVA", dec!(12.57), dec!(-65.08), dec!(-83.81))
    );
    assert_eq!(m.vendor, Vendor::Alpaca);
}

#[test]
fn alpaca_snapshots() {
    let raw: HashMap<String, alpaca_rs_client::data::models::Snapshot> =
        fixture("alpaca/snapshots.json");
    let snaps = cs::alpaca::map_snapshots(&raw).unwrap();
    assert_eq!(
        snaps.iter().map(|s| s.symbol.as_str()).collect::<Vec<_>>(),
        ["NVDA", "SOXL"]
    );
    let nvda = &snaps[0];
    assert_eq!(nvda.last_trade.as_ref().unwrap().price, dec!(231.492));
    let q = nvda.quote.as_ref().unwrap();
    assert_eq!((q.bid, q.ask), (dec!(231.47), dec!(231.5)));
    let daily = nvda.daily.as_ref().unwrap();
    assert_eq!(daily.session, d(2026, 10, 1));
    assert_eq!(
        (daily.open, daily.high, daily.low, daily.close),
        (dec!(229.975), dec!(232.285), dec!(228.16), dec!(230.86))
    );
    assert_eq!(daily.volume, dec!(100083158));
    assert_eq!(daily.vwap, Some(dec!(230.611077)));

    let soxl = &snaps[1];
    assert_eq!(soxl.last_trade.as_ref().unwrap().price, dec!(153.69));
    let prev = soxl.prev_daily.as_ref().unwrap();
    assert_eq!((prev.session, prev.close), (d(2026, 9, 30), dec!(147.86)));
}

#[test]
fn alpaca_daily_bars() {
    let raw: alpaca_rs_client::data::models::SymbolBarsResponse =
        fixture("alpaca/bars_1d_nvda.json");
    assert_eq!(raw.bars.len(), 80);
    let bars: Vec<DailyBar> = raw
        .bars
        .iter()
        .map(|b| cs::alpaca::map_bar("NVDA", b).unwrap())
        .collect();
    // Captured newest first; the session dates are New York dates.
    assert_eq!(bars[0].session, d(2026, 10, 1));
    assert_eq!(bars[79].session, d(2026, 6, 9));
    assert_eq!(bars[0].close, dec!(230.86));
    assert_eq!(bars[0].trades, Some(2_587_796));
    // No weekend sessions: daily bars land on trading days only.
    use chrono::Datelike;
    assert!(bars
        .iter()
        .all(|b| b.session.weekday().number_from_monday() <= 5));
}

#[test]
fn alpaca_news_is_cleaned_and_capped() {
    let raw: alpaca_rs_client::data::models::NewsResponse = fixture("alpaca/news_nvda.json");
    let items: Vec<NewsItem> = raw
        .news
        .iter()
        .filter_map(|a| cs::alpaca::map_news(a, LIMITS))
        .collect();
    assert_eq!(items.len(), 8);
    let first = &items[0];
    assert!(first
        .headline
        .starts_with("Trump Reportedly Says Government 'Might' Take a Stake"));
    assert!(first.headline.chars().count() <= LIMITS.headline_chars);
    assert_eq!(first.publisher.as_deref(), Some("benzinga"));
    assert_eq!(
        first.published_at,
        Utc.with_ymd_and_hms(2026, 10, 2, 1, 54, 21).unwrap()
    );
    assert!(first.symbols.iter().any(|s| s == "NVDA"));
    for n in &items {
        assert!(n.headline.chars().count() <= LIMITS.headline_chars);
        assert!(n
            .summary
            .as_ref()
            .is_none_or(|s| s.chars().count() <= LIMITS.summary_chars));
        assert!(!n.headline.contains('\n'));
    }
}

/// The bounded read (`news_until`) on the same capture: only the articles
/// published in `[since, until]`, both ends inclusive, newest first, cut to
/// `limit`, whatever order the pages came in. The capture's stamps, newest
/// first: 10-02 01:54:21, then 10-01 19:04:58, 18:20:24, 17:35:10,
/// 16:50:07, 15:53:33, 15:25:59, 15:11:52.
#[test]
fn alpaca_news_until_keeps_the_window_newest_first() {
    let raw: alpaca_rs_client::data::models::NewsResponse = fixture("alpaca/news_nvda.json");
    let t = |h, m, s| Utc.with_ymd_and_hms(2026, 10, 1, h, m, s).unwrap();
    let (since, until) = (t(15, 25, 59), t(18, 20, 24));
    let stamps =
        |items: Vec<NewsItem>| -> Vec<_> { items.into_iter().map(|n| n.published_at).collect() };

    let all = cs::alpaca::map_news_until(&raw.news, since, until, 50, LIMITS);
    assert_eq!(
        stamps(all),
        [
            t(18, 20, 24),
            t(17, 35, 10),
            t(16, 50, 7),
            t(15, 53, 33),
            t(15, 25, 59)
        ]
    );
    let newest = cs::alpaca::map_news_until(&raw.news, since, until, 1, LIMITS);
    assert_eq!(newest.len(), 1);
    assert!(newest[0]
        .headline
        .starts_with("'Nvidia, SoftBank Make Final $20B Investment"));

    let mut reversed = raw.news.clone();
    reversed.reverse();
    assert_eq!(
        cs::alpaca::map_news_until(&reversed, since, until, 3, LIMITS),
        cs::alpaca::map_news_until(&raw.news, since, until, 3, LIMITS)
    );
    assert!(cs::alpaca::map_news_until(&raw.news, since, t(15, 0, 0), 50, LIMITS).is_empty());
}

#[test]
fn alpaca_assets() {
    let nvda: alpaca_rs_client::trading::models::Asset = fixture("alpaca/asset_nvda.json");
    let soxl: alpaca_rs_client::trading::models::Asset = fixture("alpaca/asset_soxl.json");
    let a = cs::alpaca::map_asset(&nvda);
    assert_eq!(a.symbol, "NVDA");
    assert!(a.active && a.tradable && a.us_equity);
    assert_eq!(a.shortable, Some(true));
    // CLAUDE.md recorded SOXL as not shortable on 2026-08-02; the capture
    // says otherwise. Shortability is per asset and changes over time.
    assert_eq!(cs::alpaca::map_asset(&soxl).shortable, Some(true));
}

/// The list endpoint returns the same object per asset as the single read.
#[test]
fn alpaca_listed_assets() {
    let nvda: alpaca_rs_client::trading::models::Asset = fixture("alpaca/asset_nvda.json");
    let soxl: alpaca_rs_client::trading::models::Asset = fixture("alpaca/asset_soxl.json");
    let row = |a| {
        let l = cs::alpaca::map_listed_asset(a);
        (l.symbol, l.exchange, l.tradable)
    };
    assert_eq!(row(&nvda), ("NVDA".into(), "NASDAQ".into(), true));
    assert_eq!(row(&soxl), ("SOXL".into(), "ARCA".into(), true));

    // The swing funnel admits a short only on `shortable == Some(true)`, read
    // off the list's object rather than a per-symbol asset read.
    let borrow = |a| {
        let l = cs::alpaca::map_listed_asset(a);
        (l.name, l.shortable, l.easy_to_borrow)
    };
    assert_eq!(
        borrow(&nvda),
        (
            Some("NVIDIA Corporation Common Stock".into()),
            Some(true),
            Some(true)
        )
    );
    assert_eq!(
        borrow(&soxl),
        (
            Some("Direxion Daily Semiconductor Bull 3X ETF".into()),
            Some(true),
            Some(true)
        )
    );
}

/// #226 decodes Alpaca's whole active list (~13k objects) with the client's
/// model, so one object it cannot read would cost the job its universe. The
/// scanner keeps 18 real objects from that list (#225's census: warrants,
/// units, rights, dotted classes, partnerships, ADSs); read in place, not
/// copied, so there is one capture.
#[test]
fn alpaca_listed_assets_decode_every_kind_in_the_census() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../services/scanner/tests/fixtures/alpaca/assets_census_2026-10-17.ndjson"
    );
    let text = std::fs::read_to_string(path).expect("census fixture");
    let assets: Vec<cs::ListedAsset> = text
        .lines()
        .map(|l| {
            let a: alpaca_rs_client::trading::models::Asset =
                serde_json::from_str(l).unwrap_or_else(|e| panic!("decode {l}: {e}"));
            cs::alpaca::map_listed_asset(&a)
        })
        .collect();
    assert_eq!(assets.len(), 18);
    let find = |s: &str| assets.iter().find(|a| a.symbol == s).cloned().unwrap();
    let row = |s: &str| {
        let a = find(s);
        (a.symbol, a.exchange, a.tradable)
    };
    assert_eq!(row("CDIOW"), ("CDIOW".into(), "NASDAQ".into(), true));
    assert_eq!(row("NE.WSA"), ("NE.WSA".into(), "NYSE".into(), true));
    assert_eq!(row("BRK.B"), ("BRK.B".into(), "NYSE".into(), true));

    // Every object in the census states both borrow facts and a name.
    assert!(assets
        .iter()
        .all(|a| a.name.is_some() && a.shortable.is_some() && a.easy_to_borrow.is_some()));
    let borrow = |s: &str| {
        let a = find(s);
        (a.name.unwrap(), a.shortable, a.easy_to_borrow)
    };
    assert_eq!(
        borrow("BRK.B"),
        ("BERKSHIRE HATHAWAY Class B".into(), Some(true), Some(true))
    );
    assert_eq!(
        borrow("CDIOW"),
        (
            "Cardio Diagnostics Holdings Inc Warrant".into(),
            Some(false),
            Some(false)
        )
    );
    // A listed partnership the broker will not lend, beside one it will.
    assert_eq!(
        borrow("ET"),
        (
            "Energy Transfer LP Common Units".into(),
            Some(false),
            Some(false)
        )
    );
    assert_eq!(
        borrow("MNR"),
        (
            "Mach Natural Resources LP Common Units representing Limited Partner Interests".into(),
            Some(true),
            Some(true)
        )
    );
    let shortable: Vec<&str> = assets
        .iter()
        .filter(|a| a.shortable == Some(true))
        .map(|a| a.symbol.as_str())
        .collect();
    assert_eq!(shortable, ["AAPL", "BRK.B", "MNR", "UNG", "AMX"]);
}

// ---- Alpaca, F-44 D slice 0: the swing funnel's two new reads (2026-10-23) ----

/// The named corporate actions hold the cases the swing funnel must catch:
/// CTVA's spin-off and the 2026-10-19 reverse splits. The five takeover
/// targets the candidate manager refused (SLN, PTC, OPCH, PCRX, BMBL) have
/// no merger yet: the feed lists a merger only once it is processed.
#[test]
fn alpaca_corporate_actions_named() {
    let raw: alpaca_rs_client::data::models::CorporateActionsResponse =
        fixture("alpaca/corporate_actions_named_2026-10-23.json");
    assert_eq!(raw.next_page_token, None);
    let ca = &raw.corporate_actions;

    let mut reverse: Vec<(&str, NaiveDate)> = ca
        .reverse_splits
        .iter()
        .map(|r| (r.symbol.as_str(), r.ex_date))
        .collect();
    reverse.sort();
    let oct19 = d(2026, 10, 19);
    assert_eq!(
        reverse,
        ["AMTD", "CAPS", "FRGT", "GP", "INNI", "OBAI"].map(|s| (s, oct19))
    );

    assert_eq!(ca.spin_offs.len(), 1);
    let spin = &ca.spin_offs[0];
    assert_eq!(
        (spin.source_symbol.as_str(), spin.new_symbol.as_str()),
        ("CTVA", "VYLR")
    );
    assert_eq!(spin.ex_date, d(2026, 10, 1));

    assert!(ca.cash_mergers.is_empty());
    assert!(ca.stock_mergers.is_empty());
    assert!(ca.stock_and_cash_mergers.is_empty());
    assert!(ca.forward_splits.is_empty() && ca.unit_splits.is_empty());
    assert!(ca.stock_dividends.is_empty() && ca.redemptions.is_empty());
    assert!(ca.worthless_removals.is_empty());
}

/// Six weeks of the whole market's excluded types decode on one page of
/// 1000, and each type carries the date the swing funnel reads for it.
#[test]
fn alpaca_corporate_actions_market() {
    let raw: alpaca_rs_client::data::models::CorporateActionsResponse =
        fixture("alpaca/corporate_actions_market_2026-10-23.json");
    assert_eq!(raw.next_page_token, None);
    let ca = &raw.corporate_actions;
    let counts = [
        ca.reverse_splits.len(),
        ca.forward_splits.len(),
        ca.unit_splits.len(),
        ca.stock_dividends.len(),
        ca.spin_offs.len(),
        ca.cash_mergers.len(),
        ca.stock_mergers.len(),
        ca.stock_and_cash_mergers.len(),
        ca.redemptions.len(),
        ca.worthless_removals.len(),
    ];
    assert_eq!(counts, [109, 17, 2, 5, 10, 46, 19, 4, 0, 37]);

    // A unit split names three symbols: the unit, the share and the warrant.
    let vaci = ca
        .unit_splits
        .iter()
        .find(|u| u.new_symbol == "VACI")
        .unwrap();
    assert_eq!(
        (vaci.old_symbol.as_str(), vaci.alternate_symbol.as_str()),
        ("VACI.U", "VACI.WS")
    );
    assert_eq!(vaci.effective_date, d(2026, 10, 2));

    // A worthless removal carries only its processing date.
    let achr = ca
        .worthless_removals
        .iter()
        .find(|w| w.symbol == "ACHR.WS")
        .unwrap();
    assert_eq!(achr.process_date, d(2026, 10, 6));

    // A cash merger can come without an acquirer.
    assert!(ca.cash_mergers.iter().any(|m| m.acquirer_symbol.is_none()));
}

/// Alpaca lists an announced split, spin-off, stock dividend or worthless
/// removal before it is processed, up to two months ahead. It lists no
/// merger ahead, so `pending_corporate_action` can never catch a takeover.
#[test]
fn alpaca_corporate_actions_listed_ahead() {
    let raw: alpaca_rs_client::data::models::CorporateActionsResponse =
        fixture("alpaca/corporate_actions_ahead_2026-10-23.json");
    assert_eq!(raw.next_page_token, None);
    let ca = &raw.corporate_actions;
    let counts = [
        ca.forward_splits.len(),
        ca.reverse_splits.len(),
        ca.spin_offs.len(),
        ca.stock_dividends.len(),
        ca.worthless_removals.len(),
    ];
    assert_eq!(counts, [9, 17, 1, 2, 5]);
    assert!(ca.cash_mergers.is_empty());
    assert!(ca.stock_mergers.is_empty());
    assert!(ca.stock_and_cash_mergers.is_empty());
    assert!(ca.unit_splits.is_empty() && ca.redemptions.is_empty());

    let msgs = &ca.spin_offs[0];
    assert_eq!(
        (msgs.source_symbol.as_str(), msgs.new_symbol.as_str()),
        ("MSGS", "MSGR.WI")
    );
    assert_eq!(
        (msgs.process_date, msgs.ex_date),
        (d(2026, 10, 26), d(2026, 10, 27))
    );

    // A stock dividend can be processed weeks after its ex-date.
    let scco = ca
        .stock_dividends
        .iter()
        .find(|s| s.symbol == "SCCO")
        .unwrap();
    assert_eq!(
        (scco.ex_date, scco.process_date),
        (d(2026, 11, 3), d(2026, 11, 19))
    );
}

/// No redemption was processed in 2026 up to the capture. A type with no
/// rows is left out of `corporate_actions` entirely, and an empty object
/// decodes to empty lists.
#[test]
fn alpaca_corporate_actions_empty_answer() {
    let raw: alpaca_rs_client::data::models::CorporateActionsResponse =
        fixture("alpaca/corporate_actions_redemptions_2026-10-23.json");
    assert_eq!(raw.next_page_token, None);
    assert!(raw.corporate_actions.redemptions.is_empty());
    assert!(raw.corporate_actions.reverse_splits.is_empty());
    assert!(cs::alpaca::map_corporate_actions(&raw.corporate_actions).is_empty());
}

// ---- the corporate-actions mapping (F-44 D slice 1) ----

fn corporate_actions(which: &str) -> alpaca_rs_client::data::models::CorporateActions {
    let raw: alpaca_rs_client::data::models::CorporateActionsResponse =
        fixture(&format!("alpaca/corporate_actions_{which}_2026-10-23.json"));
    raw.corporate_actions
}

/// The sort key the mapping promises.
fn sorted(actions: &[CorporateAction]) -> bool {
    let key = |a: &CorporateAction| (a.date, a.kind, a.symbols.clone(), a.id.clone());
    actions.windows(2).all(|w| key(&w[0]) <= key(&w[1]))
}

fn symbols(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// CTVA's spin-off names CTVA and VYLR on its ex-date; each 2026-10-19
/// reverse split names its own symbol on its ex-date. Sorted, the spin-off
/// (10-01) comes first.
#[test]
fn alpaca_corporate_actions_named_map() {
    let mapped = cs::alpaca::map_corporate_actions(&corporate_actions("named"));
    assert_eq!(mapped.len(), 7);
    assert!(sorted(&mapped));

    let spin = &mapped[0];
    assert_eq!(spin.kind, CorporateActionKind::SpinOff);
    assert_eq!(
        (spin.date, spin.process_date),
        (d(2026, 10, 1), d(2026, 10, 1))
    );
    assert_eq!(spin.symbols, symbols(&["CTVA", "VYLR"]));
    assert_eq!(spin.id, "76d237c3-9b37-4f23-a04f-001b16dd28bb");
    assert!(
        mapped.iter().all(|a| a.acquirer.is_none()),
        "no merger here"
    );

    let oct19 = d(2026, 10, 19);
    let reverse: Vec<(Vec<String>, NaiveDate)> = mapped[1..]
        .iter()
        .inspect(|a| assert_eq!(a.kind, CorporateActionKind::ReverseSplit))
        .map(|a| (a.symbols.clone(), a.date))
        .collect();
    assert_eq!(
        reverse,
        ["AMTD", "CAPS", "FRGT", "GP", "INNI", "OBAI"].map(|s| (symbols(&[s]), oct19))
    );

    // Each reverse split carries its ratio as sent (AMTD: 60 old shares
    // became 1), and nothing else carries one.
    let rates: Vec<(Decimal, Decimal)> = mapped[1..]
        .iter()
        .map(|a| {
            let r = a.rates.expect("a split carries its rates");
            (r.old_rate, r.new_rate)
        })
        .collect();
    assert_eq!(
        rates,
        [60, 30, 10, 5, 200, 20].map(|old| (Decimal::from(old), Decimal::ONE))
    );
    assert_eq!(spin.rates, None);
}

/// Six weeks of the whole market: every action maps once, each dated by its
/// kind's rule, and no merger names its acquirer unless the acquirer is also
/// the acquiree.
#[test]
fn alpaca_corporate_actions_market_map() {
    let raw = corporate_actions("market");
    let mapped = cs::alpaca::map_corporate_actions(&raw);
    assert_eq!(mapped.len(), 249);
    assert!(sorted(&mapped));
    let count = |k: CorporateActionKind| mapped.iter().filter(|a| a.kind == k).count();
    let counts = CorporateActionKind::ALL.map(count);
    let sdk = [
        raw.reverse_splits.len(),
        raw.forward_splits.len(),
        raw.unit_splits.len(),
        raw.stock_dividends.len(),
        raw.spin_offs.len(),
        raw.cash_mergers.len(),
        raw.stock_mergers.len(),
        raw.stock_and_cash_mergers.len(),
        raw.redemptions.len(),
        raw.worthless_removals.len(),
    ];
    assert_eq!(counts, sdk);
    assert!(mapped.iter().all(|a| !a.symbols.is_empty()));

    let by_id = |id: &str| mapped.iter().find(|a| a.id == id).unwrap();

    // Every forward and reverse split carries its ratio; no other kind does.
    let split = |k| {
        matches!(
            k,
            CorporateActionKind::ForwardSplit | CorporateActionKind::ReverseSplit
        )
    };
    assert!(mapped.iter().all(|a| a.rates.is_some() == split(a.kind)));
    // DXJ's 3-for-1 on 2026-10-09: 1 old share became 3.
    let dxj = by_id("9d1bd707-e3ac-4baa-bd79-492fdf593e77");
    assert_eq!(
        (dxj.kind, dxj.symbols.clone(), dxj.date),
        (
            CorporateActionKind::ForwardSplit,
            symbols(&["DXJ"]),
            d(2026, 10, 9)
        )
    );
    let r = dxj.rates.unwrap();
    assert_eq!((r.old_rate, r.new_rate), (dec!(1), dec!(3)));

    // A unit split names the unit, the share and the warrant, on its
    // effective date.
    let vaci = by_id("5622494d-fb52-4d49-982b-518528d69937");
    assert_eq!(vaci.kind, CorporateActionKind::UnitSplit);
    assert_eq!(vaci.symbols, symbols(&["VACI", "VACI.U", "VACI.WS"]));
    assert_eq!(vaci.date, d(2026, 10, 2));

    // A worthless removal is dated by its processing date, its only one.
    let achr = by_id("c69a8e93-a4d6-476f-8a9b-43204f5a8299");
    assert_eq!(
        (
            achr.kind,
            achr.symbols.clone(),
            achr.date,
            achr.process_date
        ),
        (
            CorporateActionKind::WorthlessRemoval,
            symbols(&["ACHR.WS"]),
            d(2026, 10, 6),
            d(2026, 10, 6)
        )
    );

    // A cash merger without an acquirer names its acquiree only.
    let wbd = by_id("6f92b531-fcf3-4c29-bb9c-98677a4aae2a");
    assert_eq!(
        raw.cash_mergers
            .iter()
            .find(|m| m.id == wbd.id)
            .unwrap()
            .acquirer_symbol,
        None
    );
    assert_eq!(
        (
            wbd.kind,
            wbd.symbols.clone(),
            wbd.date,
            wbd.acquirer.clone()
        ),
        (
            CorporateActionKind::CashMerger,
            symbols(&["WBD"]),
            d(2026, 10, 6),
            None
        )
    );
    // With one (PRYMF acquiring ATKR), still only the acquiree; the
    // acquirer rides apart.
    let atkr = by_id("db83d5b0-e517-400b-8599-bdda4616eede");
    assert_eq!(atkr.symbols, symbols(&["ATKR"]));
    assert_eq!(
        raw.cash_mergers
            .iter()
            .find(|m| m.id == atkr.id)
            .unwrap()
            .acquirer_symbol
            .as_deref(),
        Some("PRYMF")
    );
    assert_eq!(atkr.acquirer.as_deref(), Some("PRYMF"));

    // HPTO's cash merger is dated by its effective date, 22 days before it
    // was processed.
    let hpto = by_id("86682c04-4461-46d8-b0c5-94ae43f90b79");
    assert_eq!(hpto.symbols, symbols(&["HPTO"]));
    assert_eq!(
        (hpto.date, hpto.process_date),
        (d(2026, 9, 16), d(2026, 10, 8))
    );

    // One row per kind whose dates tell its rule's field apart from when it
    // was processed or paid. Each is dated by its own field (values read off
    // the capture).
    let distinct = [
        // HENI: ex 10-19, processed and paid 10-20.
        (
            "7b655e08-8cb9-4d1a-8121-bac360b33a9d",
            CorporateActionKind::ReverseSplit,
            d(2026, 10, 19),
            d(2026, 10, 20),
            symbols(&["HENI"]),
        ),
        // IBIDY: ex 10-09, processed and paid 10-08.
        (
            "63b1d1dc-3495-41bf-9ef6-78ee528ba9ab",
            CorporateActionKind::ForwardSplit,
            d(2026, 10, 9),
            d(2026, 10, 8),
            symbols(&["IBIDY"]),
        ),
        // XRPNU into XRPN and XRPNW: effective 10-09, processed 10-12, paid 10-13.
        (
            "a3daf35e-9bf1-40e5-a0f2-0be12fbb8ff0",
            CorporateActionKind::UnitSplit,
            d(2026, 10, 9),
            d(2026, 10, 12),
            symbols(&["XRPN", "XRPNU", "XRPNW"]),
        ),
        // BCON into CCNB: effective 10-01, processed and paid 10-02.
        (
            "cfea9276-364c-4841-8294-ca5a271d61c1",
            CorporateActionKind::StockMerger,
            d(2026, 10, 1),
            d(2026, 10, 2),
            symbols(&["BCON"]),
        ),
        // QRVO into SWKS: effective 10-05, processed and paid 10-06.
        (
            "e0cc33ee-36ff-4123-b580-73e83acd0be2",
            CorporateActionKind::StockAndCashMerger,
            d(2026, 10, 5),
            d(2026, 10, 6),
            symbols(&["QRVO"]),
        ),
    ];
    for (id, kind, date, process_date, named) in distinct {
        let a = by_id(id);
        assert_eq!(
            (a.kind, a.date, a.process_date, &a.symbols),
            (kind, date, process_date, &named),
            "{id}"
        );
    }

    // Every merger maps to exactly its acquiree, so an acquirer appears in
    // `symbols` only where it is the acquiree too: nine fund reorganizations
    // in this page (DCOR into DCOR, DFAC into DFAC, ...). Each carries its
    // acquirer, which is then its only symbol.
    let mergers: Vec<(&str, Option<&str>, &str)> = raw
        .cash_mergers
        .iter()
        .map(|m| {
            (
                m.id.as_str(),
                m.acquirer_symbol.as_deref(),
                m.acquiree_symbol.as_str(),
            )
        })
        .chain(raw.stock_mergers.iter().map(|m| {
            (
                m.id.as_str(),
                Some(m.acquirer_symbol.as_str()),
                m.acquiree_symbol.as_str(),
            )
        }))
        .chain(raw.stock_and_cash_mergers.iter().map(|m| {
            (
                m.id.as_str(),
                Some(m.acquirer_symbol.as_str()),
                m.acquiree_symbol.as_str(),
            )
        }))
        .collect();
    assert_eq!(mergers.len(), 46 + 19 + 4);
    let mut same_symbol = Vec::new();
    for (id, acquirer, acquiree) in mergers {
        let a = by_id(id);
        assert_eq!(a.symbols, symbols(&[acquiree]), "{id}");
        assert_eq!(a.acquirer.as_deref(), acquirer, "{id}");
        match acquirer {
            Some(acq) if acq == acquiree => same_symbol.push(acq),
            Some(acq) => assert!(!a.symbols.iter().any(|s| s == acq), "{id}"),
            None => {}
        }
    }
    same_symbol.sort();
    let nine = [
        "DCOR", "DFAC", "DFAR", "DFAS", "DFAT", "DFSV", "DUHP", "DXUV", "PLMNF",
    ];
    assert_eq!(same_symbol, nine);
    // Read off the mapped side alone: exactly those nine have an acquirer
    // that is their only symbol.
    let mut reorganized: Vec<&str> = mapped
        .iter()
        .filter_map(|a| {
            let acquirer = a.acquirer.as_deref()?;
            (a.symbols == [acquirer]).then_some(acquirer)
        })
        .collect();
    reorganized.sort();
    assert_eq!(reorganized, nine);
    // No kind but a merger carries an acquirer.
    let merger = [
        CorporateActionKind::CashMerger,
        CorporateActionKind::StockMerger,
        CorporateActionKind::StockAndCashMerger,
    ];
    assert!(mapped
        .iter()
        .all(|a| a.acquirer.is_none() || merger.contains(&a.kind)));
}

/// Every row of every captured frame, mapped: dated by its kind's own field,
/// with its processing date, naming exactly the symbols its kind names. The
/// rule is written out here a second time, field by field, so a mapping that
/// reads the wrong field for any kind fails on the rows where they differ.
#[test]
fn alpaca_corporate_actions_every_row_follows_its_kinds_rule() {
    use CorporateActionKind as K;
    let mut total = 0;
    for (which, rows) in [("named", 7), ("market", 249), ("ahead", 34)] {
        let raw = corporate_actions(which);
        let mapped = cs::alpaca::map_corporate_actions(&raw);
        assert_eq!(mapped.len(), rows, "{which}");
        let mut checked = 0;
        // `acquirer` is a merger's as sent (an empty one reads as none), and
        // none for every other kind.
        let mut expect = |id: &str,
                          kind: K,
                          date: NaiveDate,
                          process: NaiveDate,
                          named: &[&str],
                          acquirer: Option<&str>| {
            let a = mapped
                .iter()
                .find(|a| a.id == id)
                .unwrap_or_else(|| panic!("{which} {id} not mapped"));
            let mut want: Vec<String> = named
                .iter()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect();
            want.sort();
            want.dedup();
            let acquirer = acquirer.filter(|s| !s.is_empty());
            assert_eq!(
                (
                    a.kind,
                    a.date,
                    a.process_date,
                    &a.symbols,
                    a.acquirer.as_deref()
                ),
                (kind, date, process, &want, acquirer),
                "{which} {id}"
            );
            checked += 1;
        };
        for r in &raw.reverse_splits {
            expect(
                &r.id,
                K::ReverseSplit,
                r.ex_date,
                r.process_date,
                &[&r.symbol],
                None,
            );
        }
        for r in &raw.forward_splits {
            expect(
                &r.id,
                K::ForwardSplit,
                r.ex_date,
                r.process_date,
                &[&r.symbol],
                None,
            );
        }
        for r in &raw.unit_splits {
            let named = [
                r.old_symbol.as_str(),
                r.new_symbol.as_str(),
                r.alternate_symbol.as_str(),
            ];
            expect(
                &r.id,
                K::UnitSplit,
                r.effective_date,
                r.process_date,
                &named,
                None,
            );
        }
        for r in &raw.stock_dividends {
            expect(
                &r.id,
                K::StockDividend,
                r.ex_date,
                r.process_date,
                &[&r.symbol],
                None,
            );
        }
        for r in &raw.spin_offs {
            let named = [r.source_symbol.as_str(), r.new_symbol.as_str()];
            expect(&r.id, K::SpinOff, r.ex_date, r.process_date, &named, None);
        }
        for r in &raw.cash_mergers {
            let named = [r.acquiree_symbol.as_str()];
            expect(
                &r.id,
                K::CashMerger,
                r.effective_date,
                r.process_date,
                &named,
                r.acquirer_symbol.as_deref(),
            );
        }
        for r in &raw.stock_mergers {
            let named = [r.acquiree_symbol.as_str()];
            expect(
                &r.id,
                K::StockMerger,
                r.effective_date,
                r.process_date,
                &named,
                Some(r.acquirer_symbol.as_str()),
            );
        }
        for r in &raw.stock_and_cash_mergers {
            let named = [r.acquiree_symbol.as_str()];
            let (date, process) = (r.effective_date, r.process_date);
            let acquirer = Some(r.acquirer_symbol.as_str());
            expect(
                &r.id,
                K::StockAndCashMerger,
                date,
                process,
                &named,
                acquirer,
            );
        }
        for r in &raw.redemptions {
            let date = r.payable_date.unwrap_or(r.process_date);
            expect(
                &r.id,
                K::Redemption,
                date,
                r.process_date,
                &[&r.symbol],
                None,
            );
        }
        for r in &raw.worthless_removals {
            let (date, process) = (r.process_date, r.process_date);
            expect(
                &r.id,
                K::WorthlessRemoval,
                date,
                process,
                &[&r.symbol],
                None,
            );
        }
        assert_eq!(checked, rows, "{which}: every row checked once");
        total += checked;
    }
    assert_eq!(total, 7 + 249 + 34);
}

/// A known gap, pinned so it changes on purpose. VTAK's reverse split
/// renamed the listed ticker to VJET, and the wire says so (`new_symbol`),
/// but the SDK's reverse-split model has no `new_symbol`, so the mapping
/// names VTAK only. When the SDK carries it, this fails, and the mapping
/// should name both.
#[test]
fn alpaca_corporate_actions_a_renaming_reverse_split_names_its_old_ticker_only() {
    let wire: serde_json::Value = fixture("alpaca/corporate_actions_market_2026-10-23.json");
    let on_wire = wire["corporate_actions"]["reverse_splits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["symbol"] == "VTAK")
        .unwrap();
    assert_eq!(on_wire["new_symbol"], "VJET");
    assert_eq!(on_wire["id"], "2706e283-dbb1-4c01-94a8-670f08f35914");

    let mapped = cs::alpaca::map_corporate_actions(&corporate_actions("market"));
    let vtak = mapped
        .iter()
        .find(|a| a.id == "2706e283-dbb1-4c01-94a8-670f08f35914")
        .unwrap();
    assert_eq!(
        (vtak.kind, vtak.date, vtak.symbols.clone()),
        (
            CorporateActionKind::ReverseSplit,
            d(2026, 10, 5),
            symbols(&["VTAK"])
        )
    );
}

/// Announced actions listed ahead keep their own dates: MSGS's spin-off is
/// processed the day before its ex-date, SCCO's stock dividend 16 days after.
#[test]
fn alpaca_corporate_actions_ahead_map() {
    let mapped = cs::alpaca::map_corporate_actions(&corporate_actions("ahead"));
    assert_eq!(mapped.len(), 9 + 17 + 1 + 2 + 5);
    assert!(sorted(&mapped));

    let msgs = mapped
        .iter()
        .find(|a| a.kind == CorporateActionKind::SpinOff)
        .unwrap();
    assert_eq!(msgs.symbols, symbols(&["MSGR.WI", "MSGS"]));
    assert_eq!(
        (msgs.date, msgs.process_date),
        (d(2026, 10, 27), d(2026, 10, 26))
    );

    let scco = mapped
        .iter()
        .find(|a| a.symbols == symbols(&["SCCO"]))
        .unwrap();
    assert_eq!(scco.kind, CorporateActionKind::StockDividend);
    assert_eq!(
        (scco.date, scco.process_date),
        (d(2026, 11, 3), d(2026, 11, 19))
    );
}

/// The output does not depend on the order the vendor sent: every group
/// reversed maps to the same list.
#[test]
fn alpaca_corporate_actions_map_is_order_independent() {
    let raw = corporate_actions("market");
    let mut flipped = raw.clone();
    flipped.reverse_splits.reverse();
    flipped.forward_splits.reverse();
    flipped.unit_splits.reverse();
    flipped.stock_dividends.reverse();
    flipped.spin_offs.reverse();
    flipped.cash_mergers.reverse();
    flipped.stock_mergers.reverse();
    flipped.stock_and_cash_mergers.reverse();
    flipped.worthless_removals.reverse();
    let mapped = cs::alpaca::map_corporate_actions(&raw);
    assert_eq!(cs::alpaca::map_corporate_actions(&flipped), mapped);
    assert_eq!(cs::alpaca::map_corporate_actions(&raw), mapped);
}

/// The multi-symbol daily bars the swing funnel's stage 2 reads. A page
/// holds `limit` bars across symbols, in symbol order, so one symbol's bars
/// can span two pages and the client must join them by symbol. With
/// `adjustment=split`, CTVA's spin-off is not adjusted: the bars show it as a
/// one-day fall from 77.65 to 12.57.
#[test]
fn alpaca_multi_symbol_daily_bars_page_across_symbols() {
    let pages: Vec<alpaca_rs_client::data::models::BarsResponse> = (1..=3)
        .map(|p| fixture(&format!("alpaca/bars_1d_multi_p{p}_2026-10-23.json")))
        .collect();
    let tokens: Vec<Option<&str>> = pages.iter().map(|p| p.next_page_token.as_deref()).collect();
    assert_eq!(
        tokens,
        [
            Some("TlZEQXxEfDE3ODI3MDU2MDAwMDAwMDAwMDA="),
            Some("U1BZfER8MTc4MzkxNTIwMDAwMDAwMDAwMA=="),
            None
        ]
    );
    let per_page = |p: usize, s: &str| pages[p].bars.get(s).map_or(0, Vec::len);
    assert_eq!((per_page(0, "CTVA"), per_page(0, "NVDA")), (91, 9));
    assert_eq!((per_page(1, "NVDA"), per_page(1, "SPY")), (82, 18));
    assert_eq!(per_page(2, "SPY"), 73);

    let mut joined: HashMap<String, Vec<DailyBar>> = HashMap::new();
    for page in &pages {
        for (symbol, bars) in &page.bars {
            let mapped = bars.iter().map(|b| cs::alpaca::map_bar(symbol, b).unwrap());
            joined.entry(symbol.clone()).or_default().extend(mapped);
        }
    }
    for symbol in ["CTVA", "NVDA", "SPY"] {
        let bars = &joined[symbol];
        assert_eq!(bars.len(), 91, "{symbol}");
        assert_eq!(bars[0].session, d(2026, 6, 15), "{symbol}");
        assert_eq!(bars[90].session, d(2026, 10, 22), "{symbol}");
        assert!(
            bars.windows(2).all(|w| w[0].session < w[1].session),
            "{symbol} is oldest first with no repeats"
        );
    }
    let ctva = &joined["CTVA"];
    let at = |day: NaiveDate| ctva.iter().find(|b| b.session == day).unwrap().close;
    assert_eq!(at(d(2026, 9, 30)), dec!(77.65));
    assert_eq!(at(d(2026, 10, 1)), dec!(12.57));
}

/// `daily_bars_many`'s mapping on the three captured pages, merged as the SDK
/// merges them (each symbol's bars extended in page order). The capture's
/// window opens 2026-06-15, so every symbol holds 91 sessions through
/// 2026-10-22.
#[test]
fn alpaca_multi_symbol_daily_bars_map_per_symbol_up_to_until() {
    let mut merged: HashMap<String, Vec<alpaca_rs_client::data::models::Bar>> = HashMap::new();
    for p in 1..=3 {
        let page: alpaca_rs_client::data::models::BarsResponse =
            fixture(&format!("alpaca/bars_1d_multi_p{p}_2026-10-23.json"));
        for (symbol, bars) in page.bars {
            merged.entry(symbol).or_default().extend(bars);
        }
    }

    // The session the capture ended on: the newest 80 of 91, for each symbol.
    let live = cs::alpaca::map_bars_many(&merged, 80, d(2026, 10, 22));
    assert_eq!(
        live.keys().map(String::as_str).collect::<Vec<_>>(),
        ["CTVA", "NVDA", "SPY"]
    );
    for (symbol, bars) in &live {
        assert_eq!(bars.len(), 80, "{symbol}");
        assert_eq!(bars[0].session, d(2026, 7, 1), "{symbol}");
        assert_eq!(bars[79].session, d(2026, 10, 22), "{symbol}");
        assert!(bars.iter().all(|b| &b.symbol == symbol), "{symbol}");
        assert!(
            bars.windows(2).all(|w| w[0].session < w[1].session),
            "{symbol} is oldest first with no repeats"
        );
    }
    let newest = |s: &str| live[s].last().unwrap().close;
    assert_eq!(
        (newest("CTVA"), newest("NVDA"), newest("SPY")),
        (dec!(12.86), dec!(212.21), dec!(763.96))
    );

    // A past session: nothing after it, and only the 76 sessions the window
    // holds up to it (fewer than the 80 asked for). CTVA's spin-off day.
    let spin_off_day = cs::alpaca::map_bars_many(&merged, 80, d(2026, 10, 1));
    let ctva = &spin_off_day["CTVA"];
    assert_eq!(ctva.len(), 76);
    let last = ctva.last().unwrap();
    assert_eq!((last.session, last.close), (d(2026, 10, 1), dec!(12.57)));

    // The session before it: 75 bars, ending on the pre-spin-off close.
    let before = cs::alpaca::map_bars_many(&merged, 80, d(2026, 9, 30));
    let ctva = &before["CTVA"];
    assert_eq!(ctva.len(), 75);
    let last = ctva.last().unwrap();
    assert_eq!((last.session, last.close), (d(2026, 9, 30), dec!(77.65)));

    // Before the window opens: every symbol is absent, not empty.
    assert!(cs::alpaca::map_bars_many(&merged, 80, d(2026, 6, 12)).is_empty());
}

/// The `fixtures` helpers that downstream tests read (idea-scout's swing
/// funnel) are these same captures, decoded and mapped the same way.
/// `cargo test -p context-sources --features fixtures`; a workspace test run
/// turns the feature on through idea-scout's dev-dependency.
#[cfg(feature = "fixtures")]
#[test]
fn the_fixture_helpers_are_the_captures_mapped() {
    for (which, rows) in [
        ("named", 7),
        ("market", 249),
        ("ahead", 34),
        ("redemptions", 0),
    ] {
        let helper = cs::fixtures::corporate_actions(which);
        assert_eq!(helper.len(), rows, "{which}");
        assert_eq!(
            helper,
            cs::alpaca::map_corporate_actions(&corporate_actions(which)),
            "{which}"
        );
    }

    let mut merged: HashMap<String, Vec<alpaca_rs_client::data::models::Bar>> = HashMap::new();
    for p in 1..=3 {
        let page: alpaca_rs_client::data::models::BarsResponse =
            fixture(&format!("alpaca/bars_1d_multi_p{p}_2026-10-23.json"));
        for (symbol, bars) in page.bars {
            merged.entry(symbol).or_default().extend(bars);
        }
    }
    for (limit, until) in [
        (80, d(2026, 10, 22)),
        (80, d(2026, 10, 1)),
        (20, d(2026, 9, 30)),
    ] {
        assert_eq!(
            cs::fixtures::multi_daily_bars(limit, until),
            cs::alpaca::map_bars_many(&merged, limit, until),
            "{limit} until {until}"
        );
    }
    let spin_off_day = cs::fixtures::multi_daily_bars(80, d(2026, 10, 1));
    assert_eq!(
        spin_off_day.keys().map(String::as_str).collect::<Vec<_>>(),
        ["CTVA", "NVDA", "SPY"]
    );
    let ctva = &spin_off_day["CTVA"];
    assert_eq!(ctva.len(), 76);
    assert_eq!(ctva.last().unwrap().close, dec!(12.57));
}

/// The bound a bars request's `end` gets for `until`: 23:59:59 New York,
/// which on 2026-10-22 (EDT) is the next day at 03:59:59Z. Slice 0's capture
/// sent 03:59:00Z for the same session.
#[test]
fn bars_end_bound_for_the_captured_session() {
    assert_eq!(
        cs::ny_end_of_day(d(2026, 10, 22)),
        Utc.with_ymd_and_hms(2026, 10, 23, 3, 59, 59).unwrap()
    );
}

// ---------------- Massive ----------------

#[test]
fn massive_grouped_daily_keeps_every_valid_row_exactly() {
    let raw: Results<massive::models::aggs::GroupedDailyAgg> =
        fixture("massive/grouped_daily.json");
    assert_eq!(raw.results.len(), 12_583);
    let bars = cs::massive::map_grouped(&raw.results);
    assert_eq!(bars.len(), 12_583, "no row in the capture is malformed");
    assert!(bars.windows(2).all(|w| w[0].symbol <= w[1].symbol));
    assert!(bars.iter().all(|b| b.session == d(2026, 10, 1)));

    let nvda = bars.iter().find(|b| b.symbol == "NVDA").unwrap();
    assert_eq!(nvda.close, dec!(230.86));
    // Fractional-share volume survives exactly: this is why it is a Decimal.
    assert_eq!(nvda.volume, Decimal::from_str("98591999.144842").unwrap());
    assert_eq!(nvda.vwap, Some(dec!(230.6017)));
    let soxl = bars.iter().find(|b| b.symbol == "SOXL").unwrap();
    assert_eq!((soxl.open, soxl.close), (dec!(148.555), dec!(153.69)));
}

#[test]
fn massive_and_alpaca_agree_on_the_same_session() {
    let m: Results<massive::models::aggs::Agg> = fixture("massive/aggs_1d_nvda.json");
    let a: alpaca_rs_client::data::models::SymbolBarsResponse = fixture("alpaca/bars_1d_nvda.json");
    let mb = cs::massive::map_agg("NVDA", &m.results[0]).unwrap();
    let ab = cs::alpaca::map_bar("NVDA", &a.bars[0]).unwrap();
    assert_eq!(mb.session, ab.session);
    assert_eq!(
        (mb.open, mb.high, mb.low, mb.close),
        (ab.open, ab.high, ab.low, ab.close)
    );
}

#[test]
fn massive_daily_aggs() {
    let raw: Results<massive::models::aggs::Agg> = fixture("massive/aggs_1d_nvda.json");
    assert_eq!(raw.results.len(), 82);
    let mut bars: Vec<DailyBar> = raw
        .results
        .iter()
        .map(|a| cs::massive::map_agg("NVDA", a).unwrap())
        .collect();
    let oldest = bars.last().unwrap().clone();
    assert_eq!(oldest.session, d(2026, 6, 5));
    assert_eq!(oldest.close, dec!(205.1));
    assert_eq!(
        oldest.volume,
        Decimal::from_str("219655531.955688").unwrap()
    );
    // The adapter's post-processing: oldest first, newest `limit` kept.
    bars.sort_by_key(|b| b.session);
    assert!(bars.windows(2).all(|w| w[0].session < w[1].session));
}

#[test]
fn massive_news() {
    let raw: Results<massive::models::tickers::TickerNews> = fixture("massive/news_nvda.json");
    let items: Vec<NewsItem> = raw
        .results
        .iter()
        .filter_map(|n| cs::massive::map_news(n, "NVDA", LIMITS))
        .collect();
    assert_eq!(items.len(), 8);
    let first = &items[0];
    // 61 characters in the capture; the 60-character cap cuts the last one.
    assert_eq!(
        first.headline,
        "Tesla Is the Only Magnificent Seven Stock in the Red for 202"
    );
    assert_eq!(first.publisher.as_deref(), Some("The Motley Fool"));
    assert_eq!(
        first.published_at,
        Utc.with_ymd_and_hms(2026, 10, 2, 2, 37, 1).unwrap()
    );
    assert!(first.symbols.iter().any(|s| s == "NVDA"));
    assert!(items.iter().all(|n| n.vendor == Vendor::Massive));
    // Every captured article labels NVDA; only NVDA's label is kept.
    assert!(items.iter().all(|n| n.sentiment.is_some()));
}

/// The queried ticker's own `insights` label, counted per article, as the
/// S0 probe recorded them (docs/verification/2026-10-24-etf-holdings-probe.md,
/// "Sentiment labels"): INTC 3 positive, 6 neutral, 1 negative; AMD 2, 4, 4.
/// Each article also labels other tickers; those never count.
#[test]
fn massive_news_keeps_only_the_queried_tickers_label() {
    use cs::NewsSentiment::*;
    for (file, symbol, want) in [
        ("massive/news_intc_2026-10-24.json", "INTC", (3, 6, 1)),
        ("massive/news_amd_2026-10-24.json", "AMD", (2, 4, 4)),
    ] {
        let raw: Results<massive::models::tickers::TickerNews> = fixture(file);
        let items: Vec<NewsItem> = raw
            .results
            .iter()
            .filter_map(|n| cs::massive::map_news(n, symbol, LIMITS))
            .collect();
        let count = |s| items.iter().filter(|n| n.sentiment == Some(s)).count();
        assert_eq!(
            (count(Positive), count(Neutral), count(Negative)),
            want,
            "{symbol}"
        );
        // A ticker the articles never label gets no label at all.
        let other: Vec<NewsItem> = raw
            .results
            .iter()
            .filter_map(|n| cs::massive::map_news(n, "ZZZZ", LIMITS))
            .collect();
        assert!(other.iter().all(|n| n.sentiment.is_none()), "{symbol}");
    }
}

/// One page of the reference list (`limit=6`, from `ZKPU`): each ticker's
/// type and primary exchange as Massive sends them.
#[test]
fn massive_ticker_list_page() {
    let raw: Results<massive::models::tickers::Ticker> = fixture("massive/tickers_page_zkpu.json");
    let rows: Vec<(String, Option<String>, Option<String>)> = raw
        .results
        .iter()
        .filter_map(cs::massive::map_ticker)
        .map(|t| (t.symbol, t.security_type, t.primary_exchange))
        .collect();
    let s = |v: &str| Some(v.to_string());
    assert_eq!(
        rows,
        vec![
            ("ZKPU".into(), s("UNIT"), s("XNAS")),
            ("ZKPW".into(), s("WARRANT"), s("XNAS")),
            ("ZLAB".into(), s("ADRC"), s("XNAS")),
            ("ZM".into(), s("CS"), s("XNAS")),
            ("ZMAR".into(), s("ETF"), s("BATS")),
            ("ZMAY".into(), s("ETF"), s("BATS")),
        ]
    );
}

fn details(file: &str) -> cs::TickerFacts {
    let raw: One<massive::models::tickers::TickerDetails> =
        fixture(&format!("massive/ticker_details_{file}.json"));
    cs::massive::map_ticker_details(&raw.results).expect("a ticker")
}

#[test]
fn massive_ticker_details_common_stock() {
    let aapl = details("aapl");
    assert_eq!(aapl.symbol, "AAPL");
    assert_eq!(aapl.market.as_deref(), Some("stocks"));
    assert_eq!(aapl.security_type.as_deref(), Some("CS"));
    // Sent as `4.99120956e+12`: decoded from the token text, never via f64.
    assert_eq!(aapl.market_cap_usd, Some(dec!(4991209560000)));
    assert_eq!(aapl.share_class_shares_outstanding, Some(14_594_180_000));
    assert_eq!(aapl.weighted_shares_outstanding, Some(14_594_180_000));
    assert_eq!(aapl.sic_code.as_deref(), Some("3571"));
}

#[test]
fn massive_ticker_details_send_no_cap_for_a_fund() {
    let soxl = details("soxl");
    assert_eq!(soxl.security_type.as_deref(), Some("ETF"));
    assert_eq!(soxl.market_cap_usd, None);
    assert_eq!(soxl.share_class_shares_outstanding, Some(153_900_060));
    assert_eq!(soxl.weighted_shares_outstanding, None);
    assert_eq!(soxl.sic_code, None);
}

/// Massive types a SPAC's unit and a partnership's common units alike as
/// `UNIT`; the SIC code (6770, blank checks) is what tells them apart.
#[test]
fn massive_ticker_details_tell_a_spac_unit_from_a_partnership_by_sic() {
    let zkpu = details("zkpu");
    assert_eq!(zkpu.security_type.as_deref(), Some("UNIT"));
    assert_eq!(zkpu.sic_code.as_deref(), Some("6770"));
    assert_eq!(
        (zkpu.market_cap_usd, zkpu.share_class_shares_outstanding),
        (None, None)
    );

    let mnr = details("mnr");
    assert_eq!(mnr.security_type.as_deref(), Some("UNIT"));
    assert_eq!(mnr.sic_code.as_deref(), Some("1311"));
    assert_eq!(mnr.market_cap_usd, Some(dec!(1809717338.96)));
    assert_eq!(mnr.share_class_shares_outstanding, Some(166_948_094));
}

/// Asked for `ET` (NYSE), Massive answered with an OTC record holding no size
/// facts. `market` says so, so a caller can refuse to take it for the listing.
#[test]
fn massive_ticker_details_can_answer_with_another_market() {
    let et = details("et");
    assert_eq!(et.symbol, "ET");
    assert_eq!(et.market.as_deref(), Some("otc"));
    assert_eq!(et.security_type.as_deref(), Some("CS"));
    assert_eq!(
        (
            et.market_cap_usd,
            et.share_class_shares_outstanding,
            et.sic_code
        ),
        (None, None, None)
    );
}

// ---------------- Finnhub ----------------

#[test]
fn finnhub_earnings_calendar() {
    let raw: finnhub_client_rs::models::calendar::EarningsCalendar =
        fixture("finnhub/earnings_calendar.json");
    assert_eq!(raw.earnings_calendar.len(), 219);
    let events = cs::finnhub::map_earnings(&raw.earnings_calendar);
    assert_eq!(events.len(), 219);
    assert!(events
        .windows(2)
        .all(|w| (w[0].date, &w[0].symbol) <= (w[1].date, &w[1].symbol)));
    assert!(events
        .iter()
        .all(|e| e.date >= d(2026, 10, 2) && e.date <= d(2026, 10, 16)));
    // "hour": "" is unknown timing, not an error.
    assert!(events.iter().any(|e| e.time == ReportTime::Unknown));
    assert!(events.iter().any(|e| e.time == ReportTime::BeforeOpen));
    assert!(events.iter().any(|e| e.time == ReportTime::AfterClose));

    let cfg = events.iter().find(|e| e.symbol == "CFG").unwrap();
    assert_eq!(cfg.date, d(2026, 10, 16));
    assert_eq!(cfg.eps_estimate, Some(dec!(1.4016)));
    assert_eq!(cfg.revenue_estimate, Some(dec!(2359457970)));
    assert_eq!((cfg.fiscal_quarter, cfg.fiscal_year), (Some(3), Some(2026)));
}

#[test]
fn finnhub_company_news() {
    let raw: Vec<finnhub_client_rs::models::news::NewsArticle> =
        fixture("finnhub/company_news_nvda.json");
    assert_eq!(raw.len(), 249);
    let items: Vec<NewsItem> = raw
        .iter()
        .filter_map(|a| cs::finnhub::map_news(a, "NVDA", LIMITS))
        .collect();
    assert!(items.len() >= 240, "almost every row has a headline");
    let first = &items[0];
    assert!(first
        .headline
        .starts_with("These 3 Dividend Stocks Yield Less Than 10-Year"));
    assert_eq!(
        first.published_at,
        chrono::DateTime::from_timestamp(1_790_904_000, 0).unwrap()
    );
    assert_eq!(first.symbols, ["NVDA"]);
    assert_eq!(first.publisher.as_deref(), Some("Yahoo"));
}

#[test]
fn finnhub_profile_converts_millions() {
    let raw: finnhub_client_rs::models::stock::CompanyProfile =
        fixture("finnhub/profile_nvda.json");
    let p = cs::finnhub::map_profile("NVDA", &raw).unwrap();
    assert_eq!(p.name.as_deref(), Some("NVIDIA Corp"));
    assert_eq!(p.industry.as_deref(), Some("Semiconductors"));
    assert_eq!(p.ipo, Some(d(1999, 1, 22)));
    assert_eq!(p.shares_outstanding, Some(dec!(24200000000)));
    // 5563726.118953856 million, exactly: no float rounding on the way.
    assert_eq!(
        p.market_cap_usd,
        Some(Decimal::from_str("5563726118953.856000").unwrap())
    );
}

// ---------------- FRED ----------------

#[test]
fn fred_series() {
    for (series, newest_date, newest_value) in [
        ("DFF", d(2026, 9, 30), dec!(3.88)),
        ("DGS10", d(2026, 9, 30), dec!(5.29)),
        ("DGS2", d(2026, 9, 30), dec!(4.88)),
        ("VIXCLS", d(2026, 9, 30), dec!(16.34)),
        ("CPIAUCSL", d(2026, 8, 1), dec!(334.131)),
        ("UNRATE", d(2026, 8, 1), dec!(4.1)),
    ] {
        let raw: fred_client_rs::types::observation::Observations =
            fixture(&format!("fred/{series}.json"));
        let obs = cs::fred::map_observations(series, &raw).unwrap();
        assert_eq!(obs.len(), 30, "{series}");
        assert_eq!(obs[0].date, newest_date, "{series}");
        assert_eq!(obs[0].value, Some(newest_value), "{series}");
        assert!(
            obs.windows(2).all(|w| w[0].date > w[1].date),
            "{series} newest first"
        );
    }
}

#[test]
fn fred_missing_value_is_none_not_an_error() {
    let raw: fred_client_rs::types::observation::Observations = fixture("fred/DGS10.json");
    let obs = cs::fred::map_observations("DGS10", &raw).unwrap();
    // Labor Day: Treasury markets closed, FRED writes ".".
    let labor_day = obs.iter().find(|o| o.date == d(2026, 9, 7)).unwrap();
    assert_eq!(labor_day.value, None);
}

/// Massive's whole-market snapshot wraps its rows as `{"tickers": [...]}`;
/// the client unwraps that internally, so the test does the same.
#[derive(Deserialize)]
struct Tickers {
    tickers: Vec<massive::models::snapshot::TickerSnapshot>,
}

fn market_snapshot(which: &str) -> HashMap<String, cs::MarketSnapshot> {
    let raw: Tickers = fixture(&format!("massive/snapshot_{which}_2026-10-19.json"));
    raw.tickers
        .iter()
        .filter_map(cs::massive::map_ticker_snapshot)
        .map(|s| (s.symbol.clone(), s))
        .collect()
}

/// After the close (22:44Z): today's close and the previous one, exactly as
/// Alpaca's daily bars held them in the same probe; a fractional exponent-form
/// volume decoded exactly; no trade or quote on this plan.
#[test]
fn massive_market_snapshot_after_the_close() {
    let snaps = market_snapshot("after_close");
    assert_eq!(snaps.len(), 5);
    let aapl = &snaps["AAPL"];
    let day = aapl.day.as_ref().unwrap();
    let prev = aapl.prev_day.as_ref().unwrap();
    assert_eq!((day.close, day.volume), (dec!(342.94), dec!(34591752)));
    assert_eq!(
        (prev.close, prev.volume),
        (dec!(343.46), dec!(59946368.513045))
    );
    for s in snaps.values() {
        assert_eq!((&s.last_trade, &s.quote), (&None, &None), "{}", s.symbol);
    }
    let closes: Vec<_> = ["TSLA", "SOXL", "NVDA", "SPY"]
        .iter()
        .map(|t| snaps[*t].day.as_ref().unwrap().close)
        .collect();
    assert_eq!(
        closes,
        [dec!(368.06), dec!(98.65), dec!(217.09), dec!(766.48)]
    );
}

/// Before the open (09:21 ET): `day` is all zeros and `prev_day` is Friday.
#[test]
fn massive_market_snapshot_before_the_open() {
    let snaps = market_snapshot("premarket");
    let soxl = &snaps["SOXL"];
    let day = soxl.day.as_ref().unwrap();
    assert_eq!((day.close, day.volume), (Decimal::ZERO, Decimal::ZERO));
    assert_eq!(soxl.prev_day.as_ref().unwrap().close, dec!(93.67));
}

/// On AMTD's 1:60 ex-date the previous session is already on today's share
/// basis: 0.4979 × 60, and 341,003 ÷ 60 shares.
#[test]
fn massive_market_snapshot_prev_day_is_split_adjusted() {
    let snaps = market_snapshot("split_exdate");
    let prev = snaps["AMTD"].prev_day.as_ref().unwrap();
    assert_eq!(prev.close, dec!(29.874));
    assert_eq!(prev.close, dec!(0.4979) * dec!(60));
    assert_eq!(prev.volume, dec!(5683.315495));
}

// ---------------- F-50 option B: SEC EDGAR and Nasdaq Trader ----------------
//
// Captured from the paper host on 2026-12-08 by paper-run `f50b-capture`
// (see fixtures/PROVENANCE.md). Read as bytes: these sources have no vendor
// client, so the adapter's own parse is the decode.

fn bytes(path: &str) -> Vec<u8> {
    let full = format!("{}/tests/fixtures/{path}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&full).unwrap_or_else(|e| panic!("read {full}: {e}"))
}

#[test]
fn sec_cover_page_share_frame() {
    let rows =
        cs::edgar::map_frame(&bytes("sec/frame_dei_shares_CY2026Q3I_2026-12-08.json")).unwrap();
    // 4,218 rows; 19 fractional and 33 non-positive values are not counts.
    assert_eq!(rows.len(), 4_166);
    let aapl = rows.iter().find(|r| r.cik == 320_193).unwrap();
    assert_eq!((aapl.shares, aapl.end), (14_532_182_000, d(2026, 10, 23)));
    // Alphabet states its count per class, so the frame leaves it out.
    assert!(rows.iter().all(|r| r.cik != 1_652_044));
}

#[test]
fn sec_weighted_share_frame() {
    let rows =
        cs::edgar::map_frame(&bytes("sec/frame_waso_basic_CY2026Q3_2026-12-08.json")).unwrap();
    // McDonald's 706.6 (millions, misscaled by the filer) is dropped.
    assert_eq!(rows.len(), 4_211);
    assert!(rows.iter().all(|r| r.cik != 63_908));
    let googl = rows.iter().find(|r| r.cik == 1_652_044).unwrap();
    assert_eq!((googl.shares, googl.end), (12_256_000_000, d(2026, 9, 30)));
}

#[test]
fn sec_submissions_sic() {
    for (cik, sic) in [
        ("0000320193", "3571"),
        ("0001652044", "7370"),
        ("0001067983", "6331"),
        ("0001046179", "3674"),
    ] {
        let got = cs::edgar::map_submissions_sic(&bytes(&format!(
            "sec/submissions_CIK{cik}_2026-12-08.json"
        )))
        .unwrap();
        assert_eq!(got.as_deref(), Some(sic), "{cik}");
    }
}

#[test]
fn nasdaqtrader_symbol_directory() {
    let text = |p: &str| String::from_utf8(bytes(p)).unwrap();
    let nasdaq =
        cs::symdir::parse_nasdaq_listed(&text("nasdaqtrader/nasdaqlisted_2026-12-08.txt")).unwrap();
    let other =
        cs::symdir::parse_other_listed(&text("nasdaqtrader/otherlisted_2026-12-08.txt")).unwrap();
    // Test issues (ZZZTX and kin) are dropped, and so is the trailer.
    assert_eq!((nasdaq.len(), other.len()), (5_593, 7_681));
    assert!(nasdaq
        .iter()
        .chain(&other)
        .all(|l| !l.symbol.starts_with("File")));

    let all: Vec<_> = nasdaq.iter().chain(&other).cloned().collect();
    let index = cs::symdir::index(&all);
    let class = |alpaca: &str| {
        let l = index
            .get(&cs::symdir::key(alpaca))
            .unwrap_or_else(|| panic!("{alpaca} not in the directory"));
        cs::symdir::classify(&l.name, l.etf)
    };
    // Alpaca's spellings (its asset list, same capture) against the
    // directory's ACT and CQS spellings.
    assert_eq!(class("AAPL"), "CS");
    assert_eq!(class("BRK.B"), "CS");
    assert_eq!(class("ABR.PRD"), "PFD");
    assert_eq!(class("CLBR.U"), "UNIT");
    assert_eq!(class("NE.WS"), "WARRANT");
    assert_eq!(class("NE.WSA"), "WARRANT");
    assert_eq!(class("SOXL"), "ETF");
    assert_eq!(class("AIIA.RT"), "RIGHT");
    // The 2026-12-09 run's untyped sample: common lines whose letters an ACT
    // preferred or warrant spelling also reduced to (MET$A, GL$D, BW$A, F$B).
    for (sym, want) in [
        ("META", "CS"),
        ("GLD", "ETF"),
        ("BWA", "CS"),
        ("F.PRB", "NOTE"),
        ("MET.PRA", "PFD"),
        ("NEA", "CS"),
    ] {
        assert_eq!(class(sym), want, "{sym}");
    }
    let name = |alpaca: &str| index[&cs::symdir::key(alpaca)].name.clone();
    assert!(
        name("META").starts_with("Meta Platforms"),
        "{}",
        name("META")
    );
    assert!(name("BWA").starts_with("BorgWarner"), "{}", name("BWA"));
}

#[test]
fn sec_company_tickers() {
    // Captured with the operator's SEC_USER_AGENT (paper-run f50b-tickers);
    // `fields` follows `data` in this body, so columns are found by name.
    let rows =
        cs::edgar::map_company_tickers(&bytes("sec/company_tickers_exchange_2026-12-08.json"))
            .unwrap();
    assert_eq!(rows.len(), 10_341);
    let get = |t: &str| rows.iter().find(|r| r.ticker == t).unwrap();
    assert_eq!(
        (get("AAPL").cik, get("AAPL").exchange.as_deref()),
        (320_193, Some("Nasdaq"))
    );
    // Both listed classes name one filer, spelled with SEC's dash.
    assert_eq!(get("BRK-A").cik, get("BRK-B").cik);
    assert_eq!(get("GOOG").cik, 1_652_044);
    assert_eq!(get("GOOGL").cik, 1_652_044);
    // 153 rows state no exchange; they still map their filer.
    assert_eq!(rows.iter().filter(|r| r.exchange.is_none()).count(), 153);
}

// ---------- Finnhub per-stock earnings (operator 2026-12-16) ----------

#[test]
fn finnhub_symbol_calendar_reaches_the_next_report() {
    let rows = cs::finnhub::map_symbol_calendar(
        &bytes("finnhub/calendar_symbol_NVDA_2026-12-16.json"),
        "NVDA",
    )
    .unwrap();
    assert_eq!(rows.len(), 2);
    // Oldest first: the November report with actuals, then February's.
    assert_eq!(rows[0].date, NaiveDate::from_ymd_opt(2026, 11, 17).unwrap());
    assert_eq!(rows[0].eps_actual, Some(dec!(2.68)));
    assert_eq!(rows[0].revenue_actual, Some(dec!(115844000000)));
    assert_eq!(rows[1].date, NaiveDate::from_ymd_opt(2027, 2, 23).unwrap());
    assert_eq!(rows[1].eps_actual, None);
    assert_eq!(rows[1].time, cs::ReportTime::AfterClose);
    // A body under another symbol files nothing.
    let mu = bytes("finnhub/calendar_symbol_MU_2026-12-16.json");
    assert!(cs::finnhub::map_symbol_calendar(&mu, "NVDA")
        .unwrap()
        .is_empty());
    let mu = cs::finnhub::map_symbol_calendar(&mu, "MU").unwrap();
    // MU's March date has no hour yet.
    assert_eq!(mu[1].time, cs::ReportTime::Unknown);
}

#[test]
fn finnhub_eps_surprises_are_four_fiscal_quarters() {
    let raw: Vec<finnhub_client_rs::models::stock::EpsSurprise> =
        serde_json::from_slice(&bytes("finnhub/stock_earnings_NVDA_2026-12-16.json")).unwrap();
    let rows = cs::finnhub::map_eps_surprises(&raw, "NVDA");
    assert_eq!(rows.len(), 4);
    assert_eq!(
        (rows[0].fiscal_year, rows[0].fiscal_quarter, rows[0].period),
        (2027, 3, NaiveDate::from_ymd_opt(2026, 12, 31).unwrap())
    );
    assert_eq!(
        (rows[0].estimate, rows[0].actual),
        (Some(dec!(2.5252)), Some(dec!(2.68)))
    );
    assert!(cs::finnhub::map_eps_surprises(&raw, "MU").is_empty());
}
