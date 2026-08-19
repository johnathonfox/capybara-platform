//! The symbol universe: which tickers a scan covers.
//!
//! This is a VENDOR symbol list, not an instrument registry. Nothing here
//! acquires an `instrument_id`, and nothing here can be traded — the order
//! path resolves instruments through `contracts/registry/instruments.yaml` and
//! rejects anything absent from it (`risk::validate`'s `UnknownInstrument`).
//! Keeping the two apart is deliberate: the scan is ~13,000 symbols and the
//! tradeable set is a handful.

use serde::Deserialize;

/// Exchanges a scan covers. OTC is deliberately excluded: it is a different
/// liquidity and settlement regime, and its prints would dominate a gap
/// ranking without being actionable.
pub const MAJOR_EXCHANGES: &[&str] = &["NYSE", "NASDAQ", "ARCA", "BATS", "AMEX"];

#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub symbol: String,
    #[serde(default)]
    pub exchange: String,
    #[serde(default)]
    pub tradable: bool,
}

/// Filter a vendor asset list down to the scannable universe, sorted and
/// deduplicated.
///
/// Sorted because the batches are cut from this list in order: a stable
/// universe means a symbol keeps landing in the same request, so a vendor-side
/// failure affects a reproducible slice rather than a different arbitrary one
/// each pass.
pub fn scannable(assets: &[Asset]) -> Vec<String> {
    let mut out: Vec<String> = assets
        .iter()
        .filter(|a| a.tradable && MAJOR_EXCHANGES.contains(&a.exchange.as_str()))
        .map(|a| a.symbol.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Cut the universe into vendor-sized request batches.
pub fn batches(symbols: &[String], batch_size: usize) -> Vec<Vec<String>> {
    if batch_size == 0 {
        return Vec::new();
    }
    symbols.chunks(batch_size).map(|c| c.to_vec()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(symbol: &str, exchange: &str, tradable: bool) -> Asset {
        Asset {
            symbol: symbol.to_string(),
            exchange: exchange.to_string(),
            tradable,
        }
    }

    #[test]
    fn untradable_assets_are_excluded() {
        let assets = vec![
            asset("AAPL", "NASDAQ", true),
            asset("DEAD", "NASDAQ", false),
        ];

        assert_eq!(scannable(&assets), vec!["AAPL".to_string()]);
    }

    #[test]
    fn otc_is_excluded() {
        let assets = vec![asset("AAPL", "NASDAQ", true), asset("PINKY", "OTC", true)];

        assert_eq!(scannable(&assets), vec!["AAPL".to_string()]);
    }

    /// Batches are cut in order, so a stable universe keeps a symbol in the
    /// same request across passes.
    #[test]
    fn the_universe_is_sorted_and_deduplicated() {
        let assets = vec![
            asset("ZZZ", "NYSE", true),
            asset("AAA", "NYSE", true),
            asset("AAA", "NYSE", true),
        ];

        assert_eq!(
            scannable(&assets),
            vec!["AAA".to_string(), "ZZZ".to_string()]
        );
    }

    #[test]
    fn batches_cover_every_symbol_exactly_once() {
        let symbols: Vec<String> = (0..4_500).map(|i| format!("S{i:05}")).collect();

        let batched = batches(&symbols, 2_000);

        assert_eq!(batched.len(), 3);
        assert_eq!(batched[0].len(), 2_000);
        assert_eq!(batched[2].len(), 500);
        let total: usize = batched.iter().map(|b| b.len()).sum();
        assert_eq!(total, symbols.len());
    }

    #[test]
    fn a_zero_batch_size_yields_no_batches_rather_than_looping() {
        assert!(batches(&["AAPL".to_string()], 0).is_empty());
    }
}
