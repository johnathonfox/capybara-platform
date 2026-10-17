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
//! It exercises the whole vendor path on real data: the asset list, the
//! universe filter, batching, the snapshot decode, and ranking. It deliberately
//! bypasses the 04:00–09:30 ET window so it can be run at any hour.
//!
//! It CANNOT prove the pre-market numbers are right, because outside the window
//! the vendor's `dailyBar` is the last completed session. That is exactly why
//! `rank::Reference` exists, and the check below reports which branch the
//! decoder took rather than assuming one. The gap column at 02:00 ET is the
//! after-hours move against yesterday's close — a real number, just not the one
//! the screen is for. **The pre-market reading still needs a 04:00 ET run.**

use scanner::config::{Credentials, ScannerConfig};
use scanner::rank::{apply_session_volume, rank, row_from, Reference};
use scanner::universe::{batches, scannable};
use scanner::vendor::{DataClient, TradingClient};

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

    let is_session = trading.is_trading_day(today).await.expect("calendar");
    println!("today {today} is a session day: {is_session}");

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

    let rows: Vec<_> = facts.iter().filter_map(row_from).collect();
    let unrankable = facts.len() - rows.len();
    let ranked = rank(rows, cfg.top_n);
    println!("ranked {}, unrankable {}", ranked.len(), unrankable);
    assert!(!ranked.is_empty(), "no symbol produced a rankable row");

    // Ranking is by the SIZE of the move, so the board must descend in
    // absolute gap regardless of direction.
    for pair in ranked.windows(2) {
        assert!(
            pair[0].gap_pct.abs() >= pair[1].gap_pct.abs(),
            "board is not ordered by absolute gap: {} then {}",
            pair[0].symbol,
            pair[1].symbol
        );
    }

    // Which reference-close branch the decoder took, reported rather than
    // assumed. Measured 2026-08-19 08:04 ET: Alpaca does NOT roll `dailyBar`
    // at 04:00, so `Daily` is the branch that fires all through pre-market and
    // it correctly carries yesterday's close.
    let in_window = common::session::is_us_pre_market(common::time::now_unix_ns());
    let took_prev_daily = ranked
        .iter()
        .filter(|r| r.reference == Reference::PrevDaily)
        .count();
    println!(
        "in pre-market window: {in_window}; rows referencing prevDailyBar: {took_prev_daily}/{}",
        ranked.len()
    );

    // Session volume comes from a second endpoint, and is the half of the
    // board a snapshot cannot supply during pre-market.
    let mut ranked = ranked;
    let shown: Vec<String> = ranked.iter().map(|r| r.symbol.clone()).collect();
    let volumes = data
        .session_volumes(&shown, today)
        .await
        .expect("session volumes");
    for row in ranked.iter_mut() {
        if let Some(v) = volumes.get(&row.symbol) {
            apply_session_volume(row, *v);
        }
    }
    let with_volume = ranked.iter().filter(|r| r.premkt_vol.is_some()).count();
    println!("rows with session volume: {with_volume}/{}", ranked.len());
    if in_window {
        assert!(
            with_volume > 0,
            "inside the pre-market window at least some ranked movers must have traded"
        );
    }

    println!("\ntop 10 by absolute gap:");
    println!(
        "{:<8} {:>12} {:>12} {:>10} {:>14} {:>10}",
        "SYMBOL", "LAST", "PREV CLOSE", "GAP %", "SESSION VOL", "SPREAD %"
    );
    for r in ranked.iter().take(10) {
        println!(
            "{:<8} {:>12} {:>12} {:>10} {:>14} {:>10}",
            r.symbol,
            r.last,
            r.prev_close,
            r.gap_pct,
            r.premkt_vol
                .map(|v| v.to_string())
                .unwrap_or_else(|| "—".into()),
            r.spread_pct
                .map(|v| v.to_string())
                .unwrap_or_else(|| "—".into()),
        );
    }
}
