//! Redis-gated LVC round-trip. Run with a throwaway redis:7 and
//! `GATEWAY_TEST_REDIS=redis://localhost:6399 cargo test -p gateway --test lvc_it -- --ignored`.

use std::str::FromStr;

use contracts::ws::OrderSide;
use gateway::events::{OrderUpdate, QuoteUpdate};
use gateway::lvc;
use gateway::positions;
use rust_decimal::Decimal;

async fn conn() -> lvc::Conn {
    let url = std::env::var("GATEWAY_TEST_REDIS").expect("GATEWAY_TEST_REDIS");
    let client = redis::Client::open(url).unwrap();
    let mut c = client.get_multiplexed_async_connection().await.unwrap();
    let _: () = redis::cmd("FLUSHALL").query_async(&mut c).await.unwrap();
    c
}

#[tokio::test]
#[ignore]
async fn quote_and_order_and_position_roundtrip() {
    let mut c = conn().await;

    let q = QuoteUpdate {
        instrument_id: "AAPL.US".into(),
        bid_px: "100.25".into(),
        bid_sz: "5".into(),
        ask_px: "100.27".into(),
        ask_sz: "8".into(),
        mid: String::new(),
        ts_ns: 1,
    };
    lvc::set_quote(&mut c, &q).await.unwrap();
    assert_eq!(
        lvc::get_quote(&mut c, "AAPL.US").await.unwrap().bid_px,
        "100.25"
    );
    assert!(lvc::get_quote(&mut c, "MISSING").await.is_none());

    let o = OrderUpdate {
        order_id: "o1".into(),
        instrument_id: "AAPL.US".into(),
        side: "buy".into(),
        status: "filled".into(),
        qty: "10".into(),
        filled_qty: "10".into(),
        avg_fill_px: "100.26".into(),
        ts_ns: 2,
    };
    lvc::set_order(&mut c, &o).await.unwrap();
    lvc::add_order_id(&mut c, "o1").await.unwrap();
    assert_eq!(
        lvc::all_order_ids(&mut c).await.unwrap(),
        vec!["o1".to_string()]
    );
    let (orders, orders_partial) = lvc::get_orders(&mut c).await;
    assert_eq!(orders.len(), 1);
    assert!(!orders_partial, "a healthy Redis read must not be partial");

    lvc::set_position(&mut c, "AAPL.US", "10").await.unwrap();
    assert_eq!(
        lvc::get_position(&mut c, "AAPL.US")
            .await
            .unwrap()
            .as_deref(),
        Some("10")
    );
    // A genuinely-absent key round-trips as `Ok(None)`, not an error.
    assert_eq!(lvc::get_position(&mut c, "MISSING").await.unwrap(), None);
}

/// #109: every crypto venue writes the same `lvc:quote:<inst>`, and a venue
/// can deliver an OLDER observation after another venue's newer one (Kraken's
/// ticker only moves on a trade). The risk engine's freshness gate reads this
/// key, so an older quote must never replace a newer one.
#[tokio::test]
#[ignore]
async fn an_older_quote_never_replaces_a_newer_one() {
    let mut c = conn().await;
    let quote = |bid: &str, ts_ns: i64| QuoteUpdate {
        instrument_id: "BTC-USD.X".into(),
        bid_px: bid.into(),
        bid_sz: "1".into(),
        ask_px: "70000.01".into(),
        ask_sz: "1".into(),
        mid: String::new(),
        ts_ns,
    };
    // Real epoch-nanosecond magnitudes: past 2^53, so a comparison that went
    // through a double would lose the last digits.
    let newer = 1_789_000_000_000_000_200;
    lvc::set_quote(&mut c, &quote("70000.00", newer))
        .await
        .unwrap();
    let written = lvc::set_quote(&mut c, &quote("69000.00", newer - 100))
        .await
        .unwrap();
    assert!(!written, "the older quote reports that it was dropped");
    let held = lvc::get_quote(&mut c, "BTC-USD.X").await.unwrap();
    assert_eq!((held.bid_px.as_str(), held.ts_ns), ("70000.00", newer));

    lvc::set_quote(&mut c, &quote("70001.00", newer + 1))
        .await
        .unwrap();
    let held = lvc::get_quote(&mut c, "BTC-USD.X").await.unwrap();
    assert_eq!((held.bid_px.as_str(), held.ts_ns), ("70001.00", newer + 1));
}

/// A net that lands on exactly zero is removed from the cache — key deleted,
/// index entry dropped — rather than stored as a permanent "0" row (spec
/// finding: flat positions must not linger in every future snapshot).
///
/// The net here is computed the way `ingest::run_orders` computes it: a buy
/// of "10.00" followed by a matching sell of "10.00". `rust_decimal`
/// preserves the operands' scale, so the result is the `Decimal` `0.00`, not
/// `0` — the exact case a string compare against a literal `"0"` would miss.
/// `Decimal::is_zero()` must still catch it, and this test proves both that
/// it does and that `clear_position` actually removes both the key and the
/// index entry when called on that outcome.
#[tokio::test]
#[ignore]
async fn clear_position_removes_key_and_index_entry_on_net_zero() {
    let mut c = conn().await;

    // Seed a running net, same shape as what `set_position` would have
    // written after the first (buy) fill.
    lvc::set_position(&mut c, "AAPL.US", "10.00").await.unwrap();
    assert_eq!(
        lvc::get_position(&mut c, "AAPL.US")
            .await
            .unwrap()
            .as_deref(),
        Some("10.00")
    );
    assert!(
        lvc::all_position_instruments(&mut c)
            .await
            .unwrap()
            .contains(&"AAPL.US".to_string()),
        "position index must contain the instrument before it's cleared"
    );

    // `old` is the stored net after the earlier buy (seeded above). This
    // models a *different* order — a matching sell, seen for the first time
    // (`prior: None`) — arriving and bringing the net to flat, the same
    // shape `ingest::run_orders` computes per event.
    let old = Decimal::from_str("10.00").unwrap();
    let new_pos = positions::apply_delta(old, None, OrderSide::Sell, "10.00");
    assert_eq!(
        new_pos.to_string(),
        "0.00",
        "sanity: a 0.00-scale zero, not a bare 0"
    );
    assert!(new_pos.is_zero());

    lvc::clear_position(&mut c, "AAPL.US").await.unwrap();

    // Both the key and the index entry must be gone — not just one of them.
    assert_eq!(lvc::get_position(&mut c, "AAPL.US").await.unwrap(), None);
    assert!(
        !lvc::all_position_instruments(&mut c)
            .await
            .unwrap()
            .contains(&"AAPL.US".to_string()),
        "cleared instrument must no longer be indexed in lvc:positions"
    );
}
