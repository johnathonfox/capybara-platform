//! Followed equities (DECISIONS 23, #257): which ids a run may load, and the
//! history loader, `--load-followed`.
//!
//! A followed equity is a `SYM.US` id outside the registry. Its Alpaca symbol
//! comes from decision 20's pure rule (`BRK.B.US` is `BRK.B`), and its rows are
//! filed exactly as a registry equity's: SIP minutes under `ALPACA_SIP`. An id
//! that is neither a registry instrument nor followed is refused: the set is
//! core-api's to grow, and this tool must not fetch a vendor's history for a
//! symbol nobody asked for.
//!
//! The loader claims the equities whose history is missing, loads each, and
//! moves its `history_state` through `followed_store`, the one place those
//! transitions are written.

use std::collections::HashSet;

use contracts::registry::{AssetClass, Registry};

/// What a run needs to fetch one instrument: its Alpaca symbol and its tape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub venue_symbol: String,
    pub asset_class: AssetClass,
}

/// `id` as a run may load it: a registry instrument as the registry names it,
/// or a followed equity by its own symbol. Anything else is refused, naming
/// why.
pub fn target(registry: &Registry, followed: &HashSet<String>, id: &str) -> Result<Target, String> {
    if let Some(inst) = registry.get(id) {
        let venue_symbol = inst
            .venues
            .get("alpaca")
            .map(|v| v.symbol.clone())
            .ok_or_else(|| format!("{id} has no alpaca venue symbol"))?;
        return Ok(Target {
            venue_symbol,
            asset_class: inst.asset_class,
        });
    }
    if !followed_store::is_followable(registry, id) {
        return Err(format!(
            "{id} is not in the instrument registry and is not a US equity id that could be followed"
        ));
    }
    if !followed.contains(id) {
        return Err(format!(
            "{id} is not in the instrument registry and is not followed; follow it first (POST /followed-equities)"
        ));
    }
    let symbol = contracts::registry::equity_symbol_of_id(id)
        .ok_or_else(|| format!("{id} is not an equity id"))?;
    Ok(Target {
        venue_symbol: symbol.to_string(),
        asset_class: AssetClass::UsEquity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_registry_instrument_loads_as_the_registry_names_it() {
        let r = Registry::load_default().unwrap();
        let t = target(&r, &set(&[]), "BTC-USD.X").unwrap();
        assert_eq!(t.venue_symbol, "BTC/USD");
        assert_eq!(t.asset_class, AssetClass::Crypto);
        let t = target(&r, &set(&[]), "SOXL.US").unwrap();
        assert_eq!(
            (t.venue_symbol.as_str(), t.asset_class),
            ("SOXL", AssetClass::UsEquity)
        );
    }

    /// A followed equity loads by its own symbol on the equity tape, like a
    /// registry equity; the dot of a share class stays.
    #[test]
    fn a_followed_equity_loads_by_its_own_symbol() {
        let r = Registry::load_default().unwrap();
        let followed = set(&["NVDA.US", "BRK.B.US"]);
        let t = target(&r, &followed, "NVDA.US").unwrap();
        assert_eq!(
            (t.venue_symbol.as_str(), t.asset_class),
            ("NVDA", AssetClass::UsEquity)
        );
        assert_eq!(
            target(&r, &followed, "BRK.B.US").unwrap().venue_symbol,
            "BRK.B"
        );
    }

    /// A stock nobody followed, and anything that is not a stock id, is
    /// refused even when it is somehow in the set.
    #[test]
    fn an_unfollowed_stock_and_a_non_equity_are_refused() {
        let r = Registry::load_default().unwrap();
        let followed = set(&["NVDA.US", "DOGE-USD.X", "BTCUSD.US"]);
        let err = target(&r, &followed, "TSLA.US").unwrap_err();
        assert!(err.contains("not followed"), "{err}");
        for id in ["DOGE-USD.X", "BTCUSD.US", "nvda.US", "NVDA", ""] {
            assert!(target(&r, &followed, id).is_err(), "{id:?}");
        }
    }
}
