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
