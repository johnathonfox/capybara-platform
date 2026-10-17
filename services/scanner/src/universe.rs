//! The symbol universe: which tickers a scan covers.
//!
//! This is a VENDOR symbol list, not an instrument registry. Nothing here
//! acquires an `instrument_id`, and nothing here can be traded — the order
//! path resolves instruments through `contracts/registry/instruments.yaml` and
//! rejects anything absent from it (`risk::validate`'s `UnknownInstrument`).
//! Keeping the two apart is deliberate: the scan is ~13,000 symbols and the
//! tradeable set is a handful.

use serde::{Deserialize, Serialize};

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
    /// The vendor's description, e.g. "Mobix Labs, Inc Warrants". Read only
    /// to recognise a warrant or right whose symbol does not say so.
    #[serde(default)]
    pub name: String,
}

/// Why a listed asset is left out of the scan (#225).
///
/// Warrants, units and rights are not shares. Each moves on its own terms (a
/// warrant's leverage, a unit's bundle, a right's expiry), and being thin they
/// topped the gap board with moves nobody could act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonEquity {
    /// Not `contracts::registry::is_equity_symbol`'s grammar.
    Grammar,
    Warrant,
    Unit,
    Right,
}

/// How many assets each [`NonEquity`] kind removed from an otherwise
/// scannable list (tradable, on a major exchange).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Dropped {
    pub grammar: usize,
    pub warrant: usize,
    pub unit: usize,
    pub right: usize,
}

impl Dropped {
    pub fn total(&self) -> usize {
        self.grammar + self.warrant + self.unit + self.right
    }

    fn count(&mut self, kind: NonEquity) {
        match kind {
            NonEquity::Grammar => self.grammar += 1,
            NonEquity::Warrant => self.warrant += 1,
            NonEquity::Unit => self.unit += 1,
            NonEquity::Right => self.right += 1,
        }
    }
}

/// The scannable symbols, and what the equity rule left out of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Universe {
    pub symbols: Vec<String>,
    pub dropped: Dropped,
}

/// Whether an asset is something other than an equity share.
///
/// Chosen from Alpaca's own asset list (paper-run `assets-census`,
/// 2026-10-17: 13,209 tradable assets on major exchanges):
///
/// - The symbol's suffix: Nasdaq's fifth-letter codes (`W` warrant, `U` unit,
///   `R` right on a five-letter symbol) and the dotted NYSE classes (`.WS`,
///   `.WSA`, `.WT`, `.W`; `.U`; `.RT`, `.R`). It found 840, every one a
///   warrant, unit or right by its name, or (PSNYW) an American depositary
///   warrant.
/// - A name containing "warrant": 11 more warrants with other suffixes
///   (OPENZ, NE.WSA, ZKPW, ...), and no share.
/// - A name ending in "right" or "rights": one more right (AMPGZ).
///
/// What the name must NOT decide: "units" names master limited partnerships
/// and trusts (ET, PAA, MNR, UNG), and "the right to receive" names ADSs (AMX,
/// WDH); all of those are shares. So a unit is known by its suffix alone, and
/// ZKPU, a unit on a three-letter base, passes. The vendor's asset type
/// replaces this rule when the reference-data job lands (#226).
///
/// `contracts::registry::is_equity_symbol` is only a grammar check: it
/// accepts `CDIOW`. It still runs first, so nothing the order path's grammar
/// refuses reaches the board.
pub fn non_equity(symbol: &str, name: &str) -> Option<NonEquity> {
    if !contracts::registry::is_equity_symbol(symbol) {
        return Some(NonEquity::Grammar);
    }
    if let Some(kind) = by_suffix(symbol) {
        return Some(kind);
    }
    let name = name.to_ascii_lowercase();
    if name.contains("warrant") {
        return Some(NonEquity::Warrant);
    }
    let name = name.trim_end();
    if name.ends_with(" right") || name.ends_with(" rights") {
        return Some(NonEquity::Right);
    }
    None
}

fn by_suffix(symbol: &str) -> Option<NonEquity> {
    if let Some((_, class)) = symbol.split_once('.') {
        return match class {
            c if c.starts_with("WS") => Some(NonEquity::Warrant),
            "WT" | "W" => Some(NonEquity::Warrant),
            "U" => Some(NonEquity::Unit),
            "RT" | "R" => Some(NonEquity::Right),
            _ => None,
        };
    }
    if symbol.len() != 5 {
        return None;
    }
    match symbol.as_bytes()[4] {
        b'W' => Some(NonEquity::Warrant),
        b'U' => Some(NonEquity::Unit),
        b'R' => Some(NonEquity::Right),
        _ => None,
    }
}

/// Filter a vendor asset list down to the scannable universe, sorted and
/// deduplicated.
///
/// Sorted because the batches are cut from this list in order: a stable
/// universe means a symbol keeps landing in the same request, so a vendor-side
/// failure affects a reproducible slice rather than a different arbitrary one
/// each pass.
///
/// What [`non_equity`] removes is counted, not silently dropped: the board
/// publishes the total, so "we excluded 900 symbols" is read, not inferred.
pub fn scannable(assets: &[Asset]) -> Universe {
    let mut dropped = Dropped::default();
    let mut out: Vec<String> = Vec::new();
    for a in assets {
        if !a.tradable || !MAJOR_EXCHANGES.contains(&a.exchange.as_str()) {
            continue;
        }
        match non_equity(&a.symbol, &a.name) {
            Some(kind) => dropped.count(kind),
            None => out.push(a.symbol.clone()),
        }
    }
    out.sort();
    out.dedup();
    Universe {
        symbols: out,
        dropped,
    }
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
            name: String::new(),
        }
    }

    /// Alpaca's own objects for 18 assets, captured from the paper host's
    /// asset list (`tests/fixtures/PROVENANCE.md`).
    fn census() -> Vec<Asset> {
        include_str!("../tests/fixtures/alpaca/assets_census_2026-10-17.ndjson")
            .lines()
            .map(|l| serde_json::from_str(l).expect("a captured asset object"))
            .collect()
    }

    fn kind_of(symbol: &str) -> Option<NonEquity> {
        let a = census()
            .into_iter()
            .find(|a| a.symbol == symbol)
            .unwrap_or_else(|| panic!("{symbol} is in the fixture"));
        non_equity(&a.symbol, &a.name)
    }

    #[test]
    fn untradable_assets_are_excluded() {
        let assets = vec![
            asset("AAPL", "NASDAQ", true),
            asset("DEAD", "NASDAQ", false),
        ];

        assert_eq!(scannable(&assets).symbols, vec!["AAPL".to_string()]);
    }

    #[test]
    fn otc_is_excluded() {
        let assets = vec![asset("AAPL", "NASDAQ", true), asset("PINKY", "OTC", true)];

        assert_eq!(scannable(&assets).symbols, vec!["AAPL".to_string()]);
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
            scannable(&assets).symbols,
            vec!["AAA".to_string(), "ZZZ".to_string()]
        );
    }

    #[test]
    fn every_kind_the_census_found_is_left_out_by_its_own_rule() {
        // Nasdaq's fifth letter.
        assert_eq!(kind_of("CDIOW"), Some(NonEquity::Warrant));
        assert_eq!(kind_of("MOBXW"), Some(NonEquity::Warrant));
        assert_eq!(kind_of("DNMXU"), Some(NonEquity::Unit));
        assert_eq!(kind_of("FVNNR"), Some(NonEquity::Right));
        // An American depositary warrant: the name says "ADW", the symbol W.
        assert_eq!(kind_of("PSNYW"), Some(NonEquity::Warrant));
        // NYSE's dotted classes.
        assert_eq!(kind_of("NE.WSA"), Some(NonEquity::Warrant));
        assert_eq!(kind_of("XFLH.RT"), Some(NonEquity::Right));
        // Only the name says so.
        assert_eq!(kind_of("OPENZ"), Some(NonEquity::Warrant));
        assert_eq!(kind_of("ZKPW"), Some(NonEquity::Warrant));
        assert_eq!(kind_of("AMPGZ"), Some(NonEquity::Right));
    }

    /// The names that would fool a name rule: limited partnerships and funds
    /// trade "units", and an ADS is "the right to receive" shares.
    #[test]
    fn shares_whose_names_say_units_or_right_stay_in() {
        for s in ["AAPL", "BRK.B", "MNR", "ET", "UNG", "AMX", "WDH"] {
            assert_eq!(kind_of(s), None, "{s} is a share");
        }
    }

    /// The rule's one known miss, kept visible: a unit on a three-letter base
    /// has no fifth letter, and a name cannot tell it from a partnership unit.
    #[test]
    fn a_unit_on_a_three_letter_base_is_not_caught_by_this_rule() {
        assert_eq!(kind_of("ZKPU"), None);
    }

    #[test]
    fn the_universe_counts_what_it_left_out_by_kind() {
        let u = scannable(&census());

        assert_eq!(
            u.dropped,
            Dropped {
                grammar: 0,
                warrant: 6,
                unit: 1,
                right: 3,
            }
        );
        assert_eq!(u.dropped.total(), 10);
        assert_eq!(
            u.symbols,
            ["AAPL", "AMX", "BRK.B", "ET", "MNR", "UNG", "WDH", "ZKPU"]
        );
    }

    /// Only an asset the scan would otherwise cover is counted: an untradable
    /// warrant or an OTC one was never going to be on the board.
    #[test]
    fn a_drop_is_counted_only_where_the_asset_would_have_been_scanned() {
        let assets = vec![
            asset("ABCDW", "NASDAQ", true),
            asset("EFGHW", "NASDAQ", false),
            asset("IJKLW", "OTC", true),
            asset("btc/usd", "NASDAQ", true),
        ];

        let u = scannable(&assets);

        assert!(u.symbols.is_empty());
        assert_eq!(u.dropped.warrant, 1);
        assert_eq!(u.dropped.grammar, 1);
        assert_eq!(u.dropped.total(), 2);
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
