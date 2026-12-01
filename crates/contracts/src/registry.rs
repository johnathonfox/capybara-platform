//! Instrument registry: the only source of instrument identity. Services speak
//! canonical ids (`AAPL.US`, `BTC-USD.X`); venue symbol translation lives in
//! feed handlers. The loader resolves both the slashed data-stream symbol
//! (`BTC/USD`) and the slashless order-stream symbol (`BTCUSD`) to one id — the
//! legacy `trade_updates` lesson (docs/legacy/LESSONS.md §3).
//!
//! # Synthetic US equities (DECISIONS 20)
//!
//! Beyond the static file, any well-formed `SYM.US` id names the US equity
//! whose Alpaca symbol is `SYM`. That rule is pure — no I/O, no cache — so it
//! works in WASM and on every exit path. [`Registry::get`] and
//! [`Registry::resolve`] stay static-only; callers that should accept
//! synthetic equities use [`Registry::instrument`] and
//! [`Registry::resolve_broker`]. Whether a synthetic equity may be OPENED is
//! a separate, fail-closed check against Alpaca's asset list in core-api.
use std::borrow::Cow;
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
    /// Whether the strategy factory may author strategies for this
    /// instrument, on a schedule or on request. `false` reserves it for a
    /// dedicated desk (DECISIONS 33: SOXL.US, SOXS.US). Defaults `true`, so
    /// every entry without the key, and every synthetic `SYM.US`, is open.
    #[serde(default = "factory_default")]
    pub factory: bool,
}

fn factory_default() -> bool {
    true
}

/// The Alpaca venue key, as written in `instruments.yaml`.
pub const ALPACA: &str = "alpaca";
/// Suffix of every US-equity instrument id.
pub const EQUITY_ID_SUFFIX: &str = ".US";
/// Longest Alpaca us_equity symbol this rule accepts.
const MAX_EQUITY_SYMBOL_LEN: usize = 10;

/// Where an instrument's identity came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    /// Listed in `instruments.yaml`.
    Registry,
    /// Derived from the `SYM.US` rule; not in the file.
    Synthetic,
}

/// Alpaca us_equity symbol grammar: 1 to 10 characters of `A-Z` and `.`,
/// starting with a letter, with no `..` and no trailing `.`. Accepts `AAPL`
/// and `BRK.B`; refuses `aapl`, `.A`, `A.`, `A..B`, `BTC/USD` and `""`.
pub fn is_equity_symbol(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_EQUITY_SYMBOL_LEN {
        return false;
    }
    if !bytes[0].is_ascii_uppercase() || bytes[bytes.len() - 1] == b'.' {
        return false;
    }
    if s.contains("..") {
        return false;
    }
    bytes.iter().all(|b| b.is_ascii_uppercase() || *b == b'.')
}

/// `BRK.B` -> `BRK.B.US`, or `None` if `alpaca_symbol` is not an equity
/// symbol.
pub fn synthetic_equity_id(alpaca_symbol: &str) -> Option<String> {
    is_equity_symbol(alpaca_symbol).then(|| format!("{alpaca_symbol}{EQUITY_ID_SUFFIX}"))
}

/// `BRK.B.US` -> `BRK.B`, or `None` if `id` is not a well-formed equity id.
pub fn equity_symbol_of_id(id: &str) -> Option<&str> {
    id.strip_suffix(EQUITY_ID_SUFFIX)
        .filter(|sym| is_equity_symbol(sym))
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
    /// A static us_equity whose id is not `<alpaca symbol>.US`. Static and
    /// synthetic identity must never disagree about which id a symbol has.
    #[error("us_equity {id} must be {expected} (its alpaca symbol + .US)")]
    EquityIdMismatch { id: String, expected: String },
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
            if inst.asset_class == AssetClass::UsEquity {
                if let Some(alpaca) = inst.venues.get(ALPACA) {
                    let expected = synthetic_equity_id(&alpaca.symbol)
                        .unwrap_or_else(|| format!("{}{EQUITY_ID_SUFFIX}", alpaca.symbol));
                    if inst.id != expected {
                        return Err(RegistryError::EquityIdMismatch {
                            id: inst.id.clone(),
                            expected,
                        });
                    }
                }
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

    /// The instrument for `id`: the static entry if there is one, otherwise a
    /// synthetic US equity for a well-formed `SYM.US` id.
    ///
    /// Refuses (`None`) a synthetic id whose symbol a static instrument
    /// already owns under another id — `BTCUSD.US` is refused because
    /// `BTCUSD` is `BTC-USD.X`'s order-stream symbol — so one broker symbol
    /// can never map to two ledger keys.
    pub fn instrument(&self, id: &str) -> Option<Cow<'_, Instrument>> {
        if let Some(inst) = self.get(id) {
            return Some(Cow::Borrowed(inst));
        }
        let symbol = equity_symbol_of_id(id)?;
        if self.resolve(ALPACA, symbol).is_some() {
            return None;
        }
        let mut venues = HashMap::new();
        venues.insert(
            ALPACA.to_string(),
            Venue {
                symbol: symbol.to_string(),
                order_stream_symbol: None,
                quote_adjust: None,
            },
        );
        Some(Cow::Owned(Instrument {
            id: id.to_string(),
            asset_class: AssetClass::UsEquity,
            quote_ccy: None,
            venues,
            factory: true,
        }))
    }

    /// Whether `id` is static, synthetic, or neither (`None`).
    pub fn provenance(&self, id: &str) -> Option<Provenance> {
        match self.instrument(id)? {
            Cow::Borrowed(_) => Some(Provenance::Registry),
            Cow::Owned(_) => Some(Provenance::Synthetic),
        }
    }

    /// Resolve a symbol a BROKER reported (an order update, a position) to an
    /// instrument id. Static symbols resolve as [`Registry::resolve`] does.
    /// Otherwise a synthetic equity id is produced, but only when the venue
    /// is Alpaca AND the broker's own payload says `us_equity` — an unknown
    /// crypto symbol stays unresolved rather than being misfiled as a stock.
    pub fn resolve_broker(
        &self,
        venue: &str,
        symbol: &str,
        broker_asset_class: Option<&str>,
    ) -> Option<Cow<'_, str>> {
        if let Some(id) = self.resolve(venue, symbol) {
            return Some(Cow::Borrowed(id));
        }
        if venue != ALPACA || broker_asset_class != Some("us_equity") {
            return None;
        }
        synthetic_equity_id(symbol).map(Cow::Owned)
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
        assert_eq!(r.len(), 8);
        // SOXX (2026-12-01): the index watch's chart, reserved from the factory.
        assert_eq!(r.resolve("alpaca", "SOXX"), Some("SOXX.US"));
        assert!(!r.get("SOXX.US").unwrap().factory);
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

    #[test]
    fn equity_symbol_grammar() {
        for ok in ["A", "AAPL", "BRK.B", "ABCDEFGHIJ", "A.B.C"] {
            assert!(is_equity_symbol(ok), "{ok} should be accepted");
        }
        for bad in [
            "",
            "aapl",
            "Aapl",
            ".A",
            "A.",
            "A..B",
            "ABCDEFGHIJK",
            "BTC/USD",
            "AB1",
            "1AB",
            "A-B",
            "A B",
        ] {
            assert!(!is_equity_symbol(bad), "{bad:?} should be refused");
        }
    }

    #[test]
    fn id_and_symbol_round_trip() {
        assert_eq!(synthetic_equity_id("BRK.B").as_deref(), Some("BRK.B.US"));
        assert_eq!(equity_symbol_of_id("BRK.B.US"), Some("BRK.B"));
        assert_eq!(equity_symbol_of_id("NVDA.US"), Some("NVDA"));
        assert_eq!(equity_symbol_of_id("nvda.US"), None);
        assert_eq!(equity_symbol_of_id("NVDA"), None);
        assert_eq!(equity_symbol_of_id(".US"), None);
        assert_eq!(equity_symbol_of_id("SOL-USD.X"), None);
        assert_eq!(synthetic_equity_id("btc/usd"), None);
    }

    #[test]
    fn static_instruments_win_and_keep_their_venues() {
        let r = reg();
        let aapl = r.instrument("AAPL.US").unwrap();
        assert!(matches!(aapl, Cow::Borrowed(_)));
        assert!(aapl.venues.contains_key("massive"));
        assert_eq!(r.provenance("AAPL.US"), Some(Provenance::Registry));
        assert_eq!(r.provenance("BTC-USD.X"), Some(Provenance::Registry));
    }

    #[test]
    fn well_formed_equity_ids_are_synthetic() {
        let r = reg();
        let nvda = r.instrument("NVDA.US").unwrap();
        assert!(matches!(nvda, Cow::Owned(_)));
        assert_eq!(nvda.id, "NVDA.US");
        assert_eq!(nvda.asset_class, AssetClass::UsEquity);
        assert_eq!(nvda.venues[ALPACA].symbol, "NVDA");
        assert_eq!(nvda.venues.len(), 1);
        assert_eq!(r.provenance("NVDA.US"), Some(Provenance::Synthetic));
        // `get` and `resolve` stay static-only.
        assert!(r.get("NVDA.US").is_none());
        assert_eq!(r.resolve(ALPACA, "NVDA"), None);
    }

    #[test]
    fn malformed_and_crypto_ids_are_not_synthesized() {
        let r = reg();
        for bad in [
            "nvda.US",
            "NVDA",
            "SOL-USD.X",
            "DOGE-USD.X",
            "A..B.US",
            ".US",
            "N/A.US",
        ] {
            assert!(r.instrument(bad).is_none(), "{bad} must not resolve");
            assert_eq!(r.provenance(bad), None);
        }
    }

    #[test]
    fn synthetic_id_cannot_claim_a_static_symbol() {
        // BTCUSD is BTC-USD.X's order-stream symbol.
        assert!(reg().instrument("BTCUSD.US").is_none());
    }

    #[test]
    fn resolve_broker_synthesizes_only_alpaca_us_equities() {
        let r = reg();
        assert_eq!(
            r.resolve_broker(ALPACA, "NVDA", Some("us_equity"))
                .as_deref(),
            Some("NVDA.US")
        );
        assert_eq!(r.resolve_broker(ALPACA, "NVDA", Some("crypto")), None);
        assert_eq!(r.resolve_broker(ALPACA, "NVDA", None), None);
        assert_eq!(r.resolve_broker("kraken", "NVDA", Some("us_equity")), None);
        assert_eq!(r.resolve_broker(ALPACA, "SOLUSD", Some("crypto")), None);
        // Static symbols resolve regardless of the reported class.
        assert_eq!(
            r.resolve_broker(ALPACA, "BTCUSD", Some("crypto"))
                .as_deref(),
            Some("BTC-USD.X")
        );
        assert_eq!(
            r.resolve_broker(ALPACA, "AAPL", None).as_deref(),
            Some("AAPL.US")
        );
    }

    #[test]
    fn static_equity_id_must_match_its_alpaca_symbol() {
        let y = "instruments:\n  - id: APPLE.US\n    asset_class: us_equity\n    venues: {alpaca: {symbol: AAPL}}\n";
        assert!(matches!(
            Registry::from_yaml(y),
            Err(RegistryError::EquityIdMismatch { .. })
        ));
    }

    proptest::proptest! {
            #[test]
            fn synthetic_identity_round_trips(sym in "[A-Z]([A-Z]|\\.[A-Z]){0,4}") {
                proptest::prop_assume!(is_equity_symbol(&sym));
                let id = synthetic_equity_id(&sym).unwrap();
                proptest::prop_assert_eq!(equity_symbol_of_id(&id), Some(sym.as_str()));
                let r = reg();
                if r.resolve(ALPACA, &sym).is_none() {
                    let inst = r.instrument(&id).unwrap();
                    proptest::prop_assert_eq!(&inst.venues[ALPACA].symbol, &sym);
    let resolved = r.resolve_broker(ALPACA, &sym, Some("us_equity"));
                    proptest::prop_assert_eq!(resolved.as_deref(), Some(id.as_str()));
                }
            }
        }
}
