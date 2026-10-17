//! The pure halves of following and searching: what the broker's listing
//! means for a follow, and what a search query may be.

use axum::http::StatusCode;
use contracts::followed::{refusal, status, UniverseHit};
use contracts::registry::{AssetClass, Registry};

use crate::risk::asset::{AssetFacts, Listing};

/// A refusal with the status it answers with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

fn refused(status: StatusCode, code: &'static str, message: impl Into<String>) -> Refused {
    Refused {
        status,
        code,
        message: message.into(),
    }
}

/// Whether the broker's answer for `symbol` lets it be followed. Only a
/// tradable listing does; an unknown answer fails closed (DECISIONS 23), as
/// decision 20's opening gate does: no listing, no follow.
pub fn listing_allows(symbol: &str, facts: Option<AssetFacts>) -> Result<(), Refused> {
    match facts.map(|f| f.listing) {
        Some(Listing::Tradable) => Ok(()),
        Some(Listing::NotTradable(why)) => Err(refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            refusal::NOT_TRADABLE,
            format!("The broker lists {symbol} as {why}, so it cannot be followed."),
        )),
        Some(Listing::NotListed) => Err(refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            refusal::NOT_LISTED,
            format!("The broker has no asset {symbol}."),
        )),
        None => Err(refused(
            StatusCode::SERVICE_UNAVAILABLE,
            refusal::LISTING_UNKNOWN,
            format!("Could not confirm {symbol}'s listing with the broker, so it was not followed; try again."),
        )),
    }
}

/// The longest query: the longest equity symbol the order path accepts.
pub const QUERY_MAX_CHARS: usize = 12;

/// A search query as searched: trimmed and uppercased, letters, digits,
/// `.` and `-` only. The query goes into a `LIKE` prefix, so `%` and `_`
/// must never reach it; this allow-list is what keeps them out.
pub fn search_query(raw: &str) -> Result<String, Refused> {
    let q = raw.trim().to_ascii_uppercase();
    let bad = || {
        refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad_query",
            format!(
                "Search for 1 to {QUERY_MAX_CHARS} letters, digits, dots or dashes; \"{}\" is not one.",
                raw.trim()
            ),
        )
    };
    if q.is_empty() || q.chars().count() > QUERY_MAX_CHARS {
        return Err(bad());
    }
    if !q
        .chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '.' || c == '-')
    {
        return Err(bad());
    }
    Ok(q)
}

/// The page size: the default when unset, at least one, at most the max.
pub fn search_limit(limit: Option<u32>) -> u32 {
    limit
        .unwrap_or(super::config::SEARCH_DEFAULT_LIMIT)
        .clamp(1, super::config::SEARCH_MAX_LIMIT)
}

/// Registry crypto pairs whose id or Alpaca symbol starts with `q`, as hits.
/// Crypto is never followed, so these are the only crypto results.
pub fn crypto_hits(registry: &Registry, q: &str) -> Vec<UniverseHit> {
    let mut hits: Vec<UniverseHit> = registry
        .iter()
        .filter(|i| i.asset_class == AssetClass::Crypto)
        .filter_map(|i| {
            let symbol = i.venues.get("alpaca").map(|v| v.symbol.clone())?;
            (i.id.starts_with(q) || symbol.starts_with(q)).then(|| UniverseHit {
                instrument_id: i.id.clone(),
                symbol,
                asset_class: "crypto".into(),
                exchange: None,
                security_type: None,
                cap_tier: None,
                adv20: None,
                status: status::REGISTRY.into(),
                history_state: None,
            })
        })
        .collect();
    hits.sort_by(|a, b| a.instrument_id.cmp(&b.instrument_id));
    hits
}

/// The page: crypto pairs first (there are two, and a query for `BTC` means
/// the pair before a stock named like it), then stocks in the order the
/// database ranked them, cut to `limit`.
pub fn page(crypto: Vec<UniverseHit>, equities: Vec<UniverseHit>, limit: u32) -> Vec<UniverseHit> {
    crypto
        .into_iter()
        .chain(equities)
        .take(limit as usize)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(listing: Listing) -> Option<AssetFacts> {
        Some(AssetFacts {
            listing,
            shortable: None,
        })
    }

    #[test]
    fn only_a_tradable_listing_follows() {
        assert_eq!(listing_allows("NVDA", facts(Listing::Tradable)), Ok(()));
        let e = listing_allows("XYZ", facts(Listing::NotTradable("inactive"))).unwrap_err();
        assert_eq!(
            (e.status, e.code),
            (StatusCode::UNPROCESSABLE_ENTITY, refusal::NOT_TRADABLE)
        );
        assert!(e.message.contains("inactive"), "{}", e.message);
        let e = listing_allows("XYZ", facts(Listing::NotListed)).unwrap_err();
        assert_eq!(
            (e.status, e.code),
            (StatusCode::UNPROCESSABLE_ENTITY, refusal::NOT_LISTED)
        );
    }

    /// No answer is not a yes: the follow fails closed, and says it can be
    /// retried rather than that the symbol is bad.
    #[test]
    fn an_unknown_listing_fails_closed() {
        let e = listing_allows("NVDA", None).unwrap_err();
        assert_eq!(
            (e.status, e.code),
            (StatusCode::SERVICE_UNAVAILABLE, refusal::LISTING_UNKNOWN)
        );
    }

    #[test]
    fn a_query_is_trimmed_and_uppercased() {
        assert_eq!(search_query(" nv ").unwrap(), "NV");
        assert_eq!(search_query("brk.b").unwrap(), "BRK.B");
        assert_eq!(search_query("btc-usd.x").unwrap(), "BTC-USD.X");
    }

    /// `%` and `_` would be LIKE wildcards; nothing outside the allow-list
    /// reaches the query.
    #[test]
    fn a_query_outside_the_allow_list_is_refused() {
        for q in [
            "",
            "  ",
            "N%",
            "N_",
            "NV DA",
            "BTC/USD",
            "TOOLONGSYMBOLX",
            "ñ",
        ] {
            assert!(search_query(q).is_err(), "{q:?}");
        }
        assert!(search_query("ABCDEFGHIJKL").is_ok(), "12 is the most");
    }

    #[test]
    fn the_page_size_is_bounded() {
        assert_eq!(search_limit(None), 20);
        assert_eq!(search_limit(Some(0)), 1);
        assert_eq!(search_limit(Some(7)), 7);
        assert_eq!(search_limit(Some(500)), 50);
    }

    #[test]
    fn crypto_pairs_match_by_id_or_symbol_and_come_first() {
        let r = Registry::load_default().unwrap();
        let btc = crypto_hits(&r, "BTC");
        assert_eq!(btc.len(), 1);
        assert_eq!(btc[0].instrument_id, "BTC-USD.X");
        assert_eq!(btc[0].status, status::REGISTRY);
        assert!(crypto_hits(&r, "NV").is_empty());
        let stock = UniverseHit {
            instrument_id: "BTCS.US".into(),
            symbol: "BTCS".into(),
            asset_class: "us_equity".into(),
            exchange: None,
            security_type: None,
            cap_tier: None,
            adv20: None,
            status: status::NONE.into(),
            history_state: None,
        };
        let p = page(btc, vec![stock], 20);
        assert_eq!(p[0].instrument_id, "BTC-USD.X");
        assert_eq!(p[1].instrument_id, "BTCS.US");
        assert_eq!(page(p, vec![], 1).len(), 1);
    }
}
