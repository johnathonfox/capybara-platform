//! Live vendor verification — one real scan pass against Alpaca.
//!
//! `#[ignore]`d, so `cargo test --workspace` and CI never run it: it needs
//! credentials and makes ~8 outbound requests. Run it by hand:
//!
//! ```text
//! set -a; source .env; set +a
//! SCANNER_ENABLED=true SCANNER_DATA_FEED=sip \
//!   cargo test -p scanner --test live_scan_it -- --ignored --nocapture
//! ```
//!
//! # What this proves, and what it cannot
//!
//! It exercises the whole vendor path on real data: the calendar, the asset
//! list, the universe filter, batching, the snapshot decode, ranking and the
//! window's volume. It builds the board of the window it is run in, or the
//! pre-market board outside every window, so it can be run at any hour.
//!
//! It CANNOT prove the pre-market numbers are right, because outside the window
//! the vendor's `dailyBar` is the last completed session. That is exactly why
//! `rank::Reference` exists, and the check below reports which branch the
//! decoder took rather than assuming one. The gap column at 02:00 ET is the
//! after-hours move against yesterday's close — a real number, just not the one
//! the screen is for. **The pre-market reading still needs a 04:00 ET run.**

use scanner::config::{Credentials, ScannerConfig};
use scanner::rank::{apply_window_volume, rank, row_from, Reference};
use scanner::universe::{batches, scannable};
use scanner::vendor::{volume_spans, DataClient, TradingClient};
use scanner::{should_scan, SessionHours, Window};

use chrono::Utc;
use chrono_tz::America::New_York;

#[tokio::test]
#[ignore = "hits the live Alpaca API; needs credentials"]
async fn one_real_scan_pass_over_the_whole_universe() {
    let cfg = ScannerConfig::from_env().expect("set SCANNER_ENABLED=true");
    let creds = Credentials::from_env().expect("set ALPACA_KEY_ID and ALPACA_SECRET_KEY");
    let today = Utc::now().with_timezone(&New_York).date_naive();

    let mut trading = TradingClient::new(&cfg, creds.clone()).unwrap();
    let mut data = DataClient::new(&cfg, creds).unwrap();

    let hours = trading.session_hours(today).await.expect("calendar");
    let now = common::time::now_unix_ns();
    let in_window = should_scan(now, hours.as_ref());
    let window = in_window.unwrap_or(Window::PreMarket);
    println!("today {today}: hours {hours:?}; window now {in_window:?}; building {window:?}");
    let hours = hours.unwrap_or_else(|| SessionHours::new(240, 570, 960, 1200).unwrap());

    let assets = trading.assets().await.expect("asset list");
    let universe = scannable(&assets);
    let symbols = universe.symbols;
    println!(
        "assets returned {}, scannable {}, left out as non-equity {:?}",
        assets.len(),
        symbols.len(),
        universe.dropped
    );
    assert!(
        symbols.len() > 5_000,
        "the tradable US equity universe should be thousands of symbols, got {}",
        symbols.len()
    );

    let started = std::time::Instant::now();
    let mut facts = Vec::new();
    let batched = batches(&symbols, cfg.batch_size);
    println!(
        "scanning in {} batches of {}",
        batched.len(),
        cfg.batch_size
    );
    for (i, batch) in batched.iter().enumerate() {
        let got = data
            .snapshots(batch, today)
            .await
            .unwrap_or_else(|e| panic!("batch {i} failed: {e}"));
        facts.extend(got);
    }
    let elapsed = started.elapsed();
    println!(
        "scanned {} symbols in {:.1}s on feed {}",
        facts.len(),
        elapsed.as_secs_f64(),
        cfg.feed
    );

    // The vendor omits blocks on thinly traded names, but it should answer for
    // the overwhelming majority of what it just told us is tradable.
    assert!(
        facts.len() * 10 >= symbols.len() * 9,
        "vendor answered for only {} of {} symbols",
        facts.len(),
        symbols.len()
    );

    let opens = hours.opens(window);
    let rows: Vec<_> = facts
        .iter()
        .filter_map(|f| row_from(f, window, opens))
        .collect();
    let unrankable = facts.len() - rows.len();
    let ranked = rank(rows, cfg.top_n);
    println!("ranked {}, unrankable {}", ranked.len(), unrankable);
    assert!(!ranked.is_empty(), "no symbol produced a rankable row");

    // Ranking is by the SIZE of the window's move, so the board must descend
    // in it regardless of direction.
    let moved = |r: &scanner::rank::ScanRow| match window {
        Window::AfterHours => r.chg_vs_close_pct.expect("ranked after hours").abs(),
        _ => r.gap_pct.abs(),
    };
    for pair in ranked.windows(2) {
        assert!(
            moved(&pair[0]) >= moved(&pair[1]),
            "board is not ordered by the window's move: {} then {}",
            pair[0].symbol,
            pair[1].symbol
        );
    }

    // Which reference-close branch the decoder took, reported rather than
    // assumed. Measured 2026-08-19 08:04 ET: Alpaca does NOT roll `dailyBar`
    // at 04:00, so `Daily` is the branch that fires all through pre-market and
    // it correctly carries yesterday's close.
    let took_prev_daily = ranked
        .iter()
        .filter(|r| r.reference == Reference::PrevDaily)
        .count();
    println!(
        "window {in_window:?}; rows referencing prevDailyBar: {took_prev_daily}/{}",
        ranked.len()
    );

    // The window's volume comes from a second endpoint, and is the half of
    // the board a snapshot cannot supply.
    let mut ranked = ranked;
    let shown: Vec<String> = ranked.iter().map(|r| r.symbol.clone()).collect();
    let volumes = data
        .window_volumes(
            &shown,
            &volume_spans(today, &hours, window, scanner::et_minutes(now).unwrap_or(0)),
        )
        .await
        .expect("window volumes");
    for row in ranked.iter_mut() {
        if let Some(v) = volumes.get(&row.symbol) {
            apply_window_volume(row, *v);
        }
    }
    let with_volume = ranked.iter().filter(|r| r.window_vol.is_some()).count();
    println!("rows with window volume: {with_volume}/{}", ranked.len());
    if in_window.is_some() {
        assert!(
            with_volume > 0,
            "inside a window at least some ranked movers must have traded"
        );
    }

    let dash =
        |d: Option<rust_decimal::Decimal>| d.map(|v| v.to_string()).unwrap_or_else(|| "—".into());
    println!("\ntop 10 of the {window:?} board:");
    println!(
        "{:<8} {:>12} {:>12} {:>10} {:>12} {:>10} {:>14} {:>10}",
        "SYMBOL", "LAST", "PREV CLOSE", "GAP %", "CLOSE", "CHG %", "WINDOW VOL", "SPREAD %"
    );
    for r in ranked.iter().take(10) {
        println!(
            "{:<8} {:>12} {:>12} {:>10} {:>12} {:>10} {:>14} {:>10}",
            r.symbol,
            r.last,
            r.prev_close,
            r.gap_pct,
            dash(r.session_close),
            dash(r.chg_vs_close_pct),
            r.window_vol
                .map(|v| v.to_string())
                .unwrap_or_else(|| "—".into()),
            r.spread_pct
                .map(|v| v.to_string())
                .unwrap_or_else(|| "—".into()),
        );
    }
}
