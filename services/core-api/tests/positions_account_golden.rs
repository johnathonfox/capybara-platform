//! Offline golden: decode REAL captured `GET /v2/positions` and `GET /v2/account`
//! payloads through the typed `BrokerPosition`/`BrokerAccount` structs. Ties real
//! broker REST truth to what bot-runtime's live path reads. Fully offline in CI —
//! mirrors `tests/reconcile_golden.rs`'s pattern (see `RECONCILE_PROVENANCE.md`).
//!
//! Fixtures are CAPTURED, never hand-written (LESSONS): see
//! `tests/fixtures/POSITIONS_ACCOUNT_PROVENANCE.md` for how/when they were pulled.

use std::fs;
use std::path::PathBuf;

use core_api::submit::alpaca::{BrokerAccount, BrokerPosition};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[test]
fn decodes_a_captured_positions_response() {
    let raw = fs::read_to_string(fixture("alpaca_positions.json")).expect("read fixture");
    let positions: Vec<BrokerPosition> =
        serde_json::from_str(&raw).expect("BrokerPosition decodes the captured payload");
    assert!(
        !positions.is_empty(),
        "captured fixture must contain at least one position"
    );
    for p in &positions {
        assert!(!p.symbol.is_empty());
        assert!(
            p.qty.parse::<rust_decimal::Decimal>().is_ok(),
            "qty {:?} must be decimal",
            p.qty
        );
        assert!(
            p.avg_entry_price.parse::<rust_decimal::Decimal>().is_ok(),
            "avg_entry_price {:?} must be decimal",
            p.avg_entry_price
        );
    }
}

#[test]
fn decodes_a_captured_account_response() {
    let raw = fs::read_to_string(fixture("alpaca_account.json")).expect("read fixture");
    let account: BrokerAccount =
        serde_json::from_str(&raw).expect("BrokerAccount decodes the captured payload");
    assert!(account.equity.parse::<rust_decimal::Decimal>().is_ok());
    assert!(account.last_equity.parse::<rust_decimal::Decimal>().is_ok());
}

/// Gap #24: the CAPTURED account frame decodes through the SDK's typed
/// account into `BrokerAccountSummary`, and the post-sunset PDT fields are
/// absent (None), never false or zero.
#[test]
fn decodes_a_captured_account_response_into_the_summary() {
    use core_api::submit::alpaca::BrokerAccountSummary;
    let raw = fs::read_to_string(fixture("alpaca_account.json")).expect("read fixture");
    let account: alpaca_rs_client::trading::models::Account =
        serde_json::from_str(&raw).expect("the SDK account decodes the captured payload");
    let s = BrokerAccountSummary::from(account);
    let d = |v: &str| v.parse::<rust_decimal::Decimal>().unwrap();
    assert_eq!(s.buying_power, d("64637.62"));
    assert_eq!(s.cash, d("32318.81"));
    assert_eq!(s.non_marginable_buying_power, Some(d("32318.81")));
    assert_eq!(s.daytrading_buying_power, None);
    assert_eq!(s.status, "ACTIVE");
    assert_eq!(s.crypto_status.as_deref(), Some("ACTIVE"));
    assert!(!s.trading_blocked && !s.account_blocked && !s.trade_suspended_by_user);
    assert_eq!(s.pattern_day_trader, None);
    assert_eq!(s.daytrade_count, None);
}

/// Gap #25: the CAPTURED positions frame decodes through the SDK into the
/// broker's own valuation, exactly as sent, and the order path's view of the
/// same frame is unchanged by the refactor that split them.
#[test]
fn decodes_a_captured_positions_response_into_valuations() {
    use core_api::submit::alpaca::{broker_position, BrokerPositionValuation};
    let raw = fs::read_to_string(fixture("alpaca_positions.json")).expect("read fixture");
    let positions: Vec<alpaca_rs_client::trading::models::Position> =
        serde_json::from_str(&raw).expect("the SDK position decodes the captured payload");
    let p = &positions[0];
    let d = |v: &str| Some(v.parse::<rust_decimal::Decimal>().unwrap());
    let v = BrokerPositionValuation::from(p);
    assert_eq!(v.side.as_deref(), Some("long"));
    assert_eq!(v.market_value, d("14.672674"));
    assert_eq!(v.cost_basis, d("14.66533"));
    assert_eq!(v.unrealized_pl, d("0.007344"));
    assert_eq!(v.unrealized_plpc, d("0.0005"));
    assert_eq!(v.current_price, d("63938.79"));
    // The wire scale survives: "14.672674", not "14.67" or "14.6726740".
    assert_eq!(v.market_value.unwrap().to_string(), "14.672674");

    let b = broker_position(p);
    assert_eq!(
        (
            b.symbol.as_str(),
            b.qty.as_str(),
            b.avg_entry_price.as_str(),
            b.asset_class.as_deref()
        ),
        ("BTCUSD", "0.00022948", "63906.79", Some("crypto"))
    );
}

/// S15b: a CAPTURED one-share AAPL long (paper, 2026-10-09). The broker's own
/// arithmetic, exactly as sent: market_value = qty × current_price, and
/// unrealized_pl = market_value − cost_basis. A long's market value carries
/// the sign of its quantity, as `exposure_totals`' guard expects.
#[test]
fn decodes_a_captured_aapl_long_into_its_valuation() {
    use core_api::submit::alpaca::{broker_position, BrokerPositionValuation};
    let raw = fs::read_to_string(fixture("alpaca_positions_aapl_long.json")).expect("read fixture");
    let positions: Vec<alpaca_rs_client::trading::models::Position> =
        serde_json::from_str(&raw).expect("the SDK position decodes the captured payload");
    assert_eq!(positions.len(), 1);
    let p = &positions[0];
    let d = |v: &str| v.parse::<rust_decimal::Decimal>().unwrap();
    let v = BrokerPositionValuation::from(p);
    assert_eq!(v.side.as_deref(), Some("long"));
    assert_eq!(v.market_value, Some(d("334.335")));
    assert_eq!(v.cost_basis, Some(d("334.08")));
    assert_eq!(v.unrealized_pl, Some(d("0.255")));
    assert_eq!(v.unrealized_plpc, Some(d("0.00076")));
    assert_eq!(v.current_price, Some(d("334.335")));
    let b = broker_position(p);
    assert_eq!(
        (
            b.symbol.as_str(),
            b.qty.as_str(),
            b.avg_entry_price.as_str(),
            b.asset_class.as_deref()
        ),
        ("AAPL", "1", "334.08", Some("us_equity"))
    );
    assert_eq!(
        v.market_value.unwrap(),
        d(&b.qty) * v.current_price.unwrap()
    );
    assert_eq!(
        v.unrealized_pl.unwrap(),
        v.market_value.unwrap() - v.cost_basis.unwrap()
    );
    let reg = contracts::registry::Registry::load_default().unwrap();
    assert_eq!(
        reg.resolve_broker("alpaca", &b.symbol, b.asset_class.as_deref())
            .as_deref(),
        Some("AAPL.US")
    );
}

/// S15b: the captured short's signs. `qty`, `market_value` and `cost_basis`
/// are negative, so `market_value` = qty x `current_price` still holds and the
/// web-ui totals sum it into `short` (`exposure_totals`' sign guard expects a
/// short's market value below zero).
#[test]
fn decodes_a_captured_aapl_short_with_negative_signs() {
    use core_api::submit::alpaca::{broker_position, BrokerPositionValuation};
    let raw =
        fs::read_to_string(fixture("alpaca_positions_aapl_short.json")).expect("read fixture");
    let positions: Vec<alpaca_rs_client::trading::models::Position> =
        serde_json::from_str(&raw).expect("the SDK position decodes the captured payload");
    assert_eq!(positions.len(), 1);
    let p = &positions[0];
    let d = |v: &str| v.parse::<rust_decimal::Decimal>().unwrap();
    let v = BrokerPositionValuation::from(p);
    assert_eq!(v.side.as_deref(), Some("short"));
    assert_eq!(v.market_value, Some(d("-340.02")));
    assert_eq!(v.cost_basis, Some(d("-340.04")));
    assert_eq!(v.unrealized_pl, Some(d("0.02")));
    assert_eq!(v.current_price, Some(d("340.02")));
    let b = broker_position(p);
    assert_eq!(
        (
            b.symbol.as_str(),
            b.qty.as_str(),
            b.avg_entry_price.as_str()
        ),
        ("AAPL", "-1", "340.04")
    );
    assert!(v.market_value.unwrap().is_sign_negative());
    assert_eq!(
        v.market_value.unwrap(),
        d(&b.qty) * v.current_price.unwrap()
    );
    assert_eq!(
        v.unrealized_pl.unwrap(),
        v.market_value.unwrap() - v.cost_basis.unwrap()
    );
}
