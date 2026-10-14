//! The paper host's deploy probe frames, replayed through the parsers that
//! read them in production.
//!
//! The fixtures are REAL Alpaca market-data answers, printed by
//! `deploy/runners/probe-quote-feed.sh` with the paper host's keys during the
//! `b17a131` deploy (2026-10-10 21:14Z, a Saturday) and copied byte for byte
//! from that job's log. Provenance: `fixtures/MARKET_DATA_PROVENANCE.md`.
//! Never hand-edit them; the old system's fabricated fixtures stayed green
//! while real frames failed (`docs/legacy/LESSONS.md`).
//!
//! The latest quotes go through [`TradingClient::latest_quote_detailed`]
//! against a stub serving the captured bytes, so the SDK's decode and our
//! `(Touch, QuoteMeta)` mapping are both on the path. The daily bars go
//! through the SDK's response type and then every step the levels route
//! takes: `daily_bars_from`, `completed_bars`, `atr` and `suggest`. They are
//! not served through `TradingClient::daily_bars`: the probe asked for 80
//! bars newest first, so the frame carries a `next_page_token` the SDK would
//! follow, and there is no captured second page to answer it with.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::Request;
use axum::http::header;
use axum::response::IntoResponse;
use axum::Router;
use contracts::idea::Direction;
use contracts::registry::AssetClass;
use core_api::risk::request::OrderRequest;
use core_api::submit::alpaca::{daily_bars_from, QuoteMeta, TradingClient};
use core_api::submit::gap_gate;
use core_api::submit::levels::{completed_bars, PhaseKey, ATR_PERIOD};
use rust_decimal::Decimal;
use std::str::FromStr;

const QUOTE_DEFAULT: &str = include_str!("fixtures/alpaca_latest_quote_aapl_default.json");
const QUOTE_SIP: &str = include_str!("fixtures/alpaca_latest_quote_aapl_sip.json");
const QUOTE_IEX: &str = include_str!("fixtures/alpaca_latest_quote_aapl_iex.json");
const DAILY_BARS: &str = include_str!("fixtures/alpaca_daily_bars_aapl.json");

/// When the probe ran: 2026-10-10T21:14:46Z, a Saturday.
const PROBED_AT_NS: i64 = 1_791_666_886_000_000_000;

fn d(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

/// A stub data API answering `/v2/stocks/quotes/latest` with the captured
/// frame for the feed asked for (`feed=sip`, `feed=iex`, or none for the
/// account default), byte for byte. Every query string is kept.
async fn spawn_quotes() -> (Arc<Mutex<Vec<String>>>, String) {
    let queries = Arc::new(Mutex::new(Vec::new()));
    let q = queries.clone();
    let app = Router::new().fallback(move |req: Request| {
        let q = q.clone();
        async move {
            assert_eq!(req.uri().path(), "/v2/stocks/quotes/latest");
            let query = req.uri().query().unwrap_or_default().to_string();
            q.lock().unwrap().push(query.clone());
            let feed = query.split('&').find_map(|kv| kv.strip_prefix("feed="));
            let body = match feed {
                None => QUOTE_DEFAULT,
                Some("sip") => QUOTE_SIP,
                Some("iex") => QUOTE_IEX,
                Some(other) => panic!("the probe captured no frame for feed={other}"),
            };
            ([(header::CONTENT_TYPE, "application/json")], body).into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app.into_make_service())
            .await
            .unwrap();
    });
    (queries, format!("http://{addr}"))
}

fn client(base: &str, feed: Option<alpaca_rs_client::data::DataFeed>) -> TradingClient {
    TradingClient::new(
        base.to_string(),
        base.to_string(),
        "stub-key".to_string(),
        "stub-secret".to_string(),
        Duration::from_millis(1),
        Duration::from_secs(10),
        Duration::from_secs(5),
    )
    .with_equity_quote_feed(feed)
}

/// The SIP frame decodes into the touch risk reads, every number exactly as
/// sent, and the timestamp to the nanosecond.
#[tokio::test]
async fn the_sip_latest_quote_decodes_into_the_touch_risk_reads() {
    let (queries, base) = spawn_quotes().await;
    let c = client(&base, Some(alpaca_rs_client::data::DataFeed::Sip));
    let (touch, meta) = c
        .latest_quote_detailed("AAPL", AssetClass::UsEquity)
        .await
        .unwrap()
        .expect("the frame carries AAPL");
    assert_eq!(touch.bid.to_string(), "336.02");
    assert_eq!(touch.ask.to_string(), "336.09");
    // 2026-10-09T23:59:52.905591117Z: 19:59:52 ET, the last seconds of the
    // after-hours session, with all nine fractional digits kept.
    assert_eq!(touch.ts_ns, 1_791_590_392_905_591_117);
    assert_eq!(
        meta,
        QuoteMeta {
            bid_exchange: Some("P".into()),
            ask_exchange: Some("Q".into()),
            pinned_feed_refused: false,
        }
    );
    let asked = queries.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].split('&').any(|kv| kv == "feed=sip"), "{asked:?}");
    assert!(
        asked[0].split('&').any(|kv| kv == "symbols=AAPL"),
        "{asked:?}"
    );
}

/// In this capture the account's default tape answered with the SIP frame
/// byte for byte: the paper account's default is SIP. That equality is a fact
/// of this capture, not a rule. The probe asked the two a moment apart on a
/// Saturday, with nothing quoting; a capture taken while the book moves can
/// differ even on a SIP default. The deploy probe judges only the pinned feed,
/// never this comparison.
#[tokio::test]
async fn the_account_default_answered_the_sip_quote() {
    assert_eq!(QUOTE_DEFAULT, QUOTE_SIP);
    let (queries, base) = spawn_quotes().await;
    let (touch, meta) = client(&base, None)
        .latest_quote_detailed("AAPL", AssetClass::UsEquity)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((touch.bid, touch.ask), (d("336.02"), d("336.09")));
    assert_eq!(meta.bid_exchange.as_deref(), Some("P"));
    assert!(!queries.lock().unwrap()[0].contains("feed="));
}

/// IEX's own book after the close: a 0.01 bid against a 335.99 ask, both on
/// IEX (`V`), last updated at 16:36 ET. Real, and two-sided by every check
/// that only asks for a positive bid. Its mid is half the price, which is why
/// the risk engine's size cap judges the higher side (`F-30`, below).
#[tokio::test]
async fn the_iex_latest_quote_decodes_with_its_stub_bid() {
    let (queries, base) = spawn_quotes().await;
    let (touch, meta) = client(&base, Some(alpaca_rs_client::data::DataFeed::Iex))
        .latest_quote_detailed("AAPL", AssetClass::UsEquity)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(touch.bid.to_string(), "0.01");
    assert_eq!(touch.ask.to_string(), "335.99");
    assert_eq!(touch.ts_ns, 1_791_578_166_667_843_082);
    assert_eq!(meta.bid_exchange.as_deref(), Some("V"));
    assert_eq!(meta.ask_exchange.as_deref(), Some("V"));
    assert!(!meta.pinned_feed_refused);
    assert!(queries.lock().unwrap()[0].contains("feed=iex"));
}

/// The overnight-gap gate prices a market buy at the higher side of a
/// current two-sided quote, so neither frame's price is understated: the SIP
/// ask, and IEX's ask rather than its stub bid's midpoint. Friday's
/// after-hours quotes are still current on Saturday (no regular session
/// between).
#[test]
fn the_gap_gate_prices_a_market_buy_at_each_frames_higher_side() {
    let req = OrderRequest {
        instrument_id: "AAPL.US".into(),
        side: "buy".into(),
        order_type: "market".into(),
        qty: Some("1".into()),
        time_in_force: "day".into(),
        ..Default::default()
    };
    for (frame, bid, ask) in [
        (QUOTE_SIP, "336.02", "336.09"),
        (QUOTE_IEX, "0.01", "335.99"),
    ] {
        let q: alpaca_rs_client::data::models::LatestQuotesResponse =
            serde_json::from_str(frame).unwrap();
        let q = &q.quotes["AAPL"];
        assert_eq!((q.bid_price, q.ask_price), (d(bid), d(ask)));
        let touch = core_api::risk::context::Touch {
            bid: q.bid_price,
            ask: q.ask_price,
            ts_ns: q.timestamp.timestamp_nanos_opt().unwrap(),
        };
        assert_eq!(
            gap_gate::quote_price(&req, Some(&touch), PROBED_AT_NS),
            Some(d(ask)),
            "{frame}"
        );
    }
}

/// `F-30`: the risk engine's size cap on the captured frames. Under the
/// default 25,000 cap, 100 AAPL is 16,800 at the IEX frame's mid but 33,599
/// at its ask: the mid passed it, the higher side refuses it and says so. A
/// sell is judged at the same price, and so is a sell limit far below it
/// (`F-32`). On the SIP frame, 74 shares (24,870.66 at
/// the ask) still pass: a no-false-refusal check only, since no whole share
/// count separates that frame's mid from its ask under this cap.
#[test]
fn the_size_cap_judges_each_frame_at_its_higher_side() {
    use core_api::risk::context::{MarketContext, RiskLimits, Touch};
    use core_api::risk::decision::{Decision, ViolationCode};
    let registry = contracts::registry::Registry::load_default().unwrap();
    let ctx = |frame: &str| {
        let q: alpaca_rs_client::data::models::LatestQuotesResponse =
            serde_json::from_str(frame).unwrap();
        let q = &q.quotes["AAPL"];
        MarketContext {
            quote: Some(Touch {
                bid: q.bid_price,
                ask: q.ask_price,
                ts_ns: q.timestamp.timestamp_nanos_opt().unwrap(),
            }),
            // Saturday, when the probe ran: freshness is not judged.
            market_open: false,
            now_ns: PROBED_AT_NS,
            limits: RiskLimits {
                max_notional: Decimal::from(25_000),
                max_qty: None,
            },
            max_quote_age_ns: 30_000_000_000,
            shortable: Some(true),
            net_position: Decimal::ZERO,
            listing: None,
        }
    };
    let order = |side: &str, qty: &str| OrderRequest {
        instrument_id: "AAPL.US".into(),
        side: side.into(),
        order_type: "market".into(),
        qty: Some(qty.into()),
        time_in_force: "day".into(),
        ..Default::default()
    };
    for side in ["buy", "sell"] {
        let decision =
            core_api::risk::validate::evaluate(&order(side, "100"), &ctx(QUOTE_IEX), &registry);
        let Decision::Reject(violations) = decision else {
            panic!("{side} 100 AAPL at 335.99 is over 25,000");
        };
        let v = violations
            .iter()
            .find(|v| v.code == ViolationCode::ExceedsNotional)
            .unwrap_or_else(|| panic!("{side}: {violations:?}"));
        assert_eq!(
            v.message,
            "estimated notional 33599.00 (100 at 335.99) exceeds max 25000"
        );
    }
    assert_eq!(
        core_api::risk::validate::evaluate(&order("buy", "74"), &ctx(QUOTE_SIP), &registry),
        Decision::Accept
    );

    // F-32: a sell limit at 0.01 after the close (marketability is skipped)
    // was sized at its limit, 1.00 for 100 shares. It trades at the market,
    // so it is judged at the frame's higher side.
    let mut deep = order("sell", "100");
    deep.order_type = "limit".into();
    deep.limit_price = Some("0.01".into());
    let Decision::Reject(violations) =
        core_api::risk::validate::evaluate(&deep, &ctx(QUOTE_IEX), &registry)
    else {
        panic!("100 AAPL sold at the market is over 25,000");
    };
    let v = violations
        .iter()
        .find(|v| v.code == ViolationCode::ExceedsNotional)
        .unwrap_or_else(|| panic!("{violations:?}"));
    assert_eq!(
        v.message,
        "estimated notional 33599.00 (100 at 335.99) exceeds max 25000"
    );
}

/// The SDK's decode of the captured daily-bars page, then `daily_bars_from`.
fn decoded_bars() -> Vec<core_api::submit::alpaca::DailyBar> {
    let page: alpaca_rs_client::data::models::SymbolBarsResponse =
        serde_json::from_str(DAILY_BARS).unwrap();
    assert_eq!(page.symbol, "AAPL");
    assert_eq!(page.bars.len(), 80);
    // The probe asked for `limit=80`, so more bars exist before these.
    assert!(page.next_page_token.is_some());
    // Prices land exactly as sent: a bare integer, four decimal places.
    let first = &page.bars[0];
    assert_eq!(first.open.to_string(), "331.695");
    let oct_1 = &page.bars[6];
    assert_eq!(oct_1.open.to_string(), "330");
    assert_eq!(oct_1.high.to_string(), "332.4816");
    daily_bars_from(&page.bars)
}

fn ce(y: i32, m: u32, day: u32) -> i32 {
    use chrono::Datelike;
    chrono::NaiveDate::from_ymd_opt(y, m, day)
        .unwrap()
        .num_days_from_ce()
}

/// Alpaca stamps a daily bar at Eastern midnight (04:00Z in daylight time),
/// newest first as the probe asked; `daily_bars_from` turns that into one bar
/// per Eastern session date, oldest first, with no gaps or repeats.
#[test]
fn the_daily_bars_land_oldest_first_on_their_eastern_session_dates() {
    let bars = decoded_bars();
    assert_eq!(bars.len(), 80);
    assert_eq!(bars[0].session_date, ce(2026, 6, 17));
    assert_eq!(bars[79].session_date, ce(2026, 10, 9));
    assert!(bars
        .windows(2)
        .all(|w| w[0].session_date < w[1].session_date));
    // Juneteenth (Friday 2026-06-19), Independence Day observed (Friday
    // 2026-07-03) and Labor Day (2026-09-07) are absent, as no session ran.
    for holiday in [ce(2026, 6, 19), ce(2026, 7, 3), ce(2026, 9, 7)] {
        assert!(bars.iter().all(|b| b.session_date != holiday));
    }
    let last = bars[79].ohlc;
    assert_eq!(
        (last.high, last.low, last.close),
        (d("338.61"), d("330.7"), d("336.64"))
    );
}

/// What the levels route computes from this page on the day it was taken.
/// The ATR is pinned to a value computed independently from the same JSON
/// (Python `decimal`, 40 digits, Wilder smoothing over all 80 bars), so the
/// whole chain is checked against something other than itself.
#[test]
fn the_levels_route_suggests_from_the_captured_bars() {
    let bars = decoded_bars();

    // Saturday: no session today, so every bar is complete.
    let saturday = PhaseKey {
        today: ce(2026, 10, 10),
        session_open: false,
    };
    let done = completed_bars(&bars, saturday, 80);
    assert_eq!(done.len(), 80);
    // During Friday's session, Friday's own bar is still forming.
    let friday_open = PhaseKey {
        today: ce(2026, 10, 9),
        session_open: true,
    };
    let forming = completed_bars(&bars, friday_open, 80);
    assert_eq!(forming.len(), 79);
    assert_eq!(forming.last().unwrap().session_date, ce(2026, 10, 8));

    let ohlc: Vec<_> = done.iter().map(|b| b.ohlc).collect();
    let atr = trade_idea::levels::atr(&ohlc, ATR_PERIOD).unwrap();
    assert_eq!(atr.round_dp(4), d("6.7518"));

    // A long at the SIP frame's bid with the route's defaults (k = 1, r = 2):
    // the stop rounds down and the target up, and the recomputed R:R is 2.
    let s = trade_idea::levels::suggest(Direction::Long, d("336.02"), atr, d("1"), d("2")).unwrap();
    assert_eq!((s.stop, s.target), (d("329.26"), d("349.54")));
    assert_eq!((s.risk, s.reward), (d("6.76"), d("13.52")));
    assert_eq!(s.risk_reward, d("2"));
    let s =
        trade_idea::levels::suggest(Direction::Short, d("336.02"), atr, d("1"), d("2")).unwrap();
    assert_eq!((s.stop, s.target), (d("342.78"), d("322.50")));
}

/// `F-31`: an extended-hours limit is priced through the touch, so the IEX
/// frame's stub bid priced a sell at 0.01. The spread bound (500 bps by
/// default; that book is ~10,000 wide) now prices nothing from it, on either
/// side, while the SIP frame (~2 bps) still prices 15 bps through its bid.
#[test]
fn an_extended_limit_is_priced_from_the_sip_frame_but_not_the_iex_stub() {
    use core_api::submit::close::{clamp_max_spread, extended_close_limit_px};
    let offset = Decimal::from(15);
    // The default, without reading this process's environment.
    let bound = clamp_max_spread(500);
    // As high as the bound can be configured, the stub is still refused.
    let (bid, ask) = {
        let q: alpaca_rs_client::data::models::LatestQuotesResponse =
            serde_json::from_str(QUOTE_IEX).unwrap();
        (q.quotes["AAPL"].bid_price, q.quotes["AAPL"].ask_price)
    };
    assert_eq!(
        extended_close_limit_px("sell", bid, ask, offset, clamp_max_spread(i64::MAX)),
        None
    );
    let touch = |frame: &str| {
        let q: alpaca_rs_client::data::models::LatestQuotesResponse =
            serde_json::from_str(frame).unwrap();
        let q = &q.quotes["AAPL"];
        (q.bid_price, q.ask_price)
    };
    let (bid, ask) = touch(QUOTE_IEX);
    for side in ["sell", "buy"] {
        assert_eq!(
            extended_close_limit_px(side, bid, ask, offset, bound),
            None,
            "{side}"
        );
    }
    let (bid, ask) = touch(QUOTE_SIP);
    // 336.02 x 0.9985 = 335.51597 and 336.09 x 1.0015 = 336.594135, to the cent.
    assert_eq!(
        extended_close_limit_px("sell", bid, ask, offset, bound),
        Some(d("335.52"))
    );
    assert_eq!(
        extended_close_limit_px("buy", bid, ask, offset, bound),
        Some(d("336.59"))
    );
}
