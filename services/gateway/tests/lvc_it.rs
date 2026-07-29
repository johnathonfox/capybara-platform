//! Redis-gated LVC round-trip. Run with a throwaway redis:7 and
//! `GATEWAY_TEST_REDIS=redis://localhost:6399 cargo test -p gateway --test lvc_it -- --ignored`.

use gateway::events::{OrderUpdate, QuoteUpdate};
use gateway::lvc;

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
    assert_eq!(lvc::get_orders(&mut c).await.len(), 1);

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
