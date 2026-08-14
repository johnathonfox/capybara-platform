//! Instrument registry: the only source of instrument identity. Services speak
//! canonical ids (`AAPL.US`, `BTC-USD.X`); venue symbol translation lives in
//! feed handlers. The loader resolves both the slashed data-stream symbol
//! (`BTC/USD`) and the slashless order-stream symbol (`BTCUSD`) to one id — the
//! legacy `trade_updates` lesson (docs/legacy/LESSONS.md §3).
use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetClass {
    UsEquity,
    Crypto,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Venue {
    pub symbol: String,
    /// Slashless form used by Alpaca's order/`trade_updates` stream (`BTCUSD`).
    #[serde(default)]
    pub order_stream_symbol: Option<String>,
    /// e.g. `usdt_usd`: fold the USDT/USD rate in before this venue's prices
    /// join the global mid (consolidator, phase 1).
    #[serde(default)]
    pub quote_adjust: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Instrument {
    pub id: String,
    pub asset_class: AssetClass,
    #[serde(default)]
    pub quote_ccy: Option<String>,
    pub venues: HashMap<String, Venue>,
}

#[derive(Debug, Clone, Deserialize)]
struct RawRegistry {
    instruments: Vec<Instrument>,
}

#[derive(Debug, Error)]
pub enum RegistryError {
    #[error("parse instruments.yaml: {0}")]
    Parse(#[from] serde_yaml::Error),
    #[error("duplicate instrument id: {0}")]
    DuplicateId(String),
    #[error("instrument {0} has no venues")]
    NoVenues(String),
}

/// Loaded registry with lookup indexes.
pub struct Registry {
    instruments: Vec<Instrument>,
    by_id: HashMap<String, usize>,
    by_venue_symbol: HashMap<(String, String), usize>,
}

/// The registry checked into `contracts/registry/`, embedded at build time.
pub const DEFAULT_INSTRUMENTS_YAML: &str =
    include_str!("../../../contracts/registry/instruments.yaml");

impl Registry {
    /// Parse and index a registry, enforcing the same invariants as
    /// `scripts/validate_contracts.py`: unique ids, every instrument has venues.
    pub fn from_yaml(text: &str) -> Result<Self, RegistryError> {
        let raw: RawRegistry = serde_yaml::from_str(text)?;
        let mut by_id = HashMap::new();
        let mut by_venue_symbol = HashMap::new();
        for (idx, inst) in raw.instruments.iter().enumerate() {
            if inst.venues.is_empty() {
                return Err(RegistryError::NoVenues(inst.id.clone()));
            }
            if by_id.insert(inst.id.clone(), idx).is_some() {
                return Err(RegistryError::DuplicateId(inst.id.clone()));
            }
            for (venue, v) in &inst.venues {
                by_venue_symbol.insert((venue.clone(), v.symbol.clone()), idx);
                if let Some(oss) = &v.order_stream_symbol {
                    by_venue_symbol.insert((venue.clone(), oss.clone()), idx);
                }
            }
        }
        Ok(Self {
            instruments: raw.instruments,
            by_id,
            by_venue_symbol,
        })
    }

    /// Load the registry embedded from `contracts/registry/instruments.yaml`.
    pub fn load_default() -> Result<Self, RegistryError> {
        Self::from_yaml(DEFAULT_INSTRUMENTS_YAML)
    }

    pub fn len(&self) -> usize {
        self.instruments.len()
    }

    pub fn is_empty(&self) -> bool {
        self.instruments.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&Instrument> {
        self.by_id.get(id).map(|&i| &self.instruments[i])
    }

    pub fn iter(&self) -> impl Iterator<Item = &Instrument> {
        self.instruments.iter()
    }

    /// Resolve a venue symbol — slashed (data stream) or slashless (order
    /// stream) — to its canonical instrument id.
    pub fn resolve(&self, venue: &str, symbol: &str) -> Option<&str> {
        self.by_venue_symbol
            .get(&(venue.to_string(), symbol.to_string()))
            .map(|&i| self.instruments[i].id.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg() -> Registry {
        Registry::load_default().unwrap()
    }

    #[test]
    fn loads_default_registry() {
        let r = reg();
        assert_eq!(r.len(), 6);
        assert_eq!(r.get("BTC-USD.X").unwrap().asset_class, AssetClass::Crypto);
        assert_eq!(r.get("AAPL.US").unwrap().asset_class, AssetClass::UsEquity);
        assert_eq!(r.get("SOXL.US").unwrap().asset_class, AssetClass::UsEquity);
        assert_eq!(r.resolve("alpaca", "SOXL"), Some("SOXL.US"));
        // SOXS is the INVERSE of SOXL and resolves separately — the pair is
        // the obvious place for a venue-symbol mix-up to hide, and swapping
        // them would put a short-the-sector strategy on a long-the-sector ETF
        // with nothing downstream to notice.
        assert_eq!(r.get("SOXS.US").unwrap().asset_class, AssetClass::UsEquity);
        assert_eq!(r.resolve("alpaca", "SOXS"), Some("SOXS.US"));
    }

    /// Note the Kraken row: v2 says `BTC/USD` and answers a subscription for
    /// `XBT/USD` with "Currency pair not supported" (live capture 2026-08-11).
    /// `XBT` is the classic v1 spelling; it was asserted here, in
    /// `marketdata::kraken`'s fixture, and in feed-handlers' config test —
    /// three green tests agreeing with each other and with a registry entry
    /// that Kraken itself rejected.
    #[test]
    fn resolves_slashed_and_slashless_to_same_canonical_id() {
        let r = reg();
        assert_eq!(r.resolve("alpaca", "BTC/USD"), Some("BTC-USD.X")); // data stream
        assert_eq!(r.resolve("alpaca", "BTCUSD"), Some("BTC-USD.X")); // order stream
        assert_eq!(r.resolve("kraken", "BTC/USD"), Some("BTC-USD.X"));
        assert_eq!(r.resolve("binance", "BTCUSDT"), Some("BTC-USD.X"));
        assert_eq!(r.resolve("alpaca", "ETHUSD"), Some("ETH-USD.X"));
    }

    #[test]
    fn unknown_symbol_resolves_to_none() {
        assert_eq!(reg().resolve("alpaca", "DOGE/USD"), None);
        assert_eq!(reg().resolve("nasdaq", "AAPL"), None);
    }

    #[test]
    fn duplicate_ids_rejected() {
        let y = "instruments:
  - id: X.US
    asset_class: us_equity
    venues: {alpaca: {symbol: X}}
  - id: X.US
    asset_class: us_equity
    venues: {alpaca: {symbol: Y}}
";
        assert!(matches!(
            Registry::from_yaml(y),
            Err(RegistryError::DuplicateId(_))
        ));
    }

    #[test]
    fn missing_venues_rejected() {
        let y = "instruments:\n  - id: X.US\n    asset_class: us_equity\n    venues: {}\n";
        assert!(matches!(
            Registry::from_yaml(y),
            Err(RegistryError::NoVenues(_))
        ));
    }
}
