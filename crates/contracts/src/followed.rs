//! Followed equities (DECISIONS 23, #256): `SYM.US` ids outside the registry
//! that the platform streams, stores and measures like registry equities.
//! core-api owns the set; this module is its wire format and the pure rule
//! for what may be followed, shared with the web UI.
//!
//! Identity is still decision 20's pure rule ([`synthetic_equity_id`]): a
//! followed equity gets no registry entry, and crypto is never followed.
//!
//! [`synthetic_equity_id`]: crate::registry::synthetic_equity_id

use serde::{Deserialize, Serialize};

use crate::registry::{equity_symbol_of_id, is_equity_symbol, synthetic_equity_id, Registry};

/// Why a follow or an unfollow was refused (`error` of a 4xx or 503).
pub mod refusal {
    /// Not a stock symbol or a `SYM.US` id.
    pub const MALFORMED: &str = "malformed_symbol";
    /// A registry instrument: already streamed and tradable, nothing to follow.
    pub const IN_REGISTRY: &str = "in_registry";
    /// A symbol a crypto pair owns (`BTCUSD`): not a stock.
    pub const NOT_AN_EQUITY: &str = "not_an_equity";
    /// The broker lists it but not as something an order may open.
    pub const NOT_TRADABLE: &str = "not_tradable";
    /// The broker has no such asset.
    pub const NOT_LISTED: &str = "not_listed";
    /// The broker's listing could not be read; following fails closed.
    pub const LISTING_UNKNOWN: &str = "listing_unknown";
    /// The set is at its cap (DECISIONS 23: 20 by default).
    pub const CAP_REACHED: &str = "cap_reached";
    /// Unfollow refused: something still holds the equity (see [`held_by`]).
    ///
    /// [`held_by`]: super::held_by
    pub const HELD: &str = "held";
    /// Unfollow of an id that is not followed.
    pub const NOT_FOLLOWED: &str = "not_followed";
}

/// What holds a followed equity, so it cannot be unfollowed (`held_by` of a
/// `held` refusal).
pub mod held_by {
    /// A brief on it is queued or authoring.
    pub const OPEN_BRIEF: &str = "open_brief";
    /// An approved or active strategy version trades it.
    pub const STRATEGY: &str = "strategy";
    /// The ledger holds a position in it.
    pub const POSITION: &str = "position";
    /// An order on it is still working.
    pub const OPEN_ORDER: &str = "open_order";
}

/// How much of a followed equity's history is stored. Written by the history
/// loader (#257); every equity starts at [`NONE`](history_state::NONE).
pub mod history_state {
    pub const NONE: &str = "none";
    pub const LOADING: &str = "loading";
    pub const LOADED: &str = "loaded";
}

/// Where a search hit stands.
pub mod status {
    /// In `instruments.yaml`: briefs and bots may use it today.
    pub const REGISTRY: &str = "registry";
    /// In the followed set.
    pub const FOLLOWED: &str = "followed";
    /// Neither; a brief on it would follow it first.
    pub const NONE: &str = "none";
}

/// Why followed equities were followed.
pub mod reason {
    /// A brief on it (#258).
    pub const BRIEF: &str = "brief";
    /// An admin, by hand.
    pub const OPERATOR: &str = "operator";
}

/// A refused follow, in core-api's words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

fn refuse(code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
    }
}

/// The `SYM.US` id `raw` names as an equity to follow, or why it cannot be
/// one. Takes a bare symbol in any case (`nvda`, `BRK.B`) or an id
/// (`NVDA.US`). Pure: the broker's listing and the cap are core-api's to
/// check afterwards.
pub fn check_follow(registry: &Registry, raw: &str) -> Result<String, Refusal> {
    let t = raw.trim().to_ascii_uppercase();
    if let Some(inst) = registry.get(&t) {
        return Err(refuse(
            refusal::IN_REGISTRY,
            format!(
                "{} is in the instrument registry and already tradable; there is nothing to follow.",
                inst.id
            ),
        ));
    }
    // `.X` is this platform's spelling of a crypto instrument id
    // (`BTC-USD.X`), and crypto is never followed. Without this, a dotted id
    // like `DOGEUSD.X` reads as a share class (`BRK.B`) and would reach the
    // broker as a stock.
    if t.ends_with(".X") {
        return Err(refuse(
            refusal::NOT_AN_EQUITY,
            format!(
                "{} is a crypto instrument id; only stocks are followed.",
                raw.trim()
            ),
        ));
    }
    let symbol = equity_symbol_of_id(&t).unwrap_or(&t);
    if !is_equity_symbol(symbol) {
        return Err(refuse(
            refusal::MALFORMED,
            format!("\"{}\" is not a stock symbol.", raw.trim()),
        ));
    }
    let Some(id) = synthetic_equity_id(symbol) else {
        return Err(refuse(
            refusal::MALFORMED,
            format!("\"{}\" is not a stock symbol.", raw.trim()),
        ));
    };
    if registry.get(&id).is_some() {
        return Err(refuse(
            refusal::IN_REGISTRY,
            format!("{id} is in the instrument registry and already tradable; there is nothing to follow."),
        ));
    }
    // `instrument` gives a synthetic equity for any well-formed id, except one
    // whose symbol a registry instrument already claims (`BTCUSD`, a crypto
    // pair's order-stream symbol).
    if registry.instrument(&id).is_none() {
        return Err(refuse(
            refusal::NOT_AN_EQUITY,
            format!("{symbol} belongs to a registry instrument that is not a stock."),
        ));
    }
    Ok(id)
}

/// `POST /followed-equities`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FollowRequest {
    /// A bare symbol or a `SYM.US` id.
    pub instrument: String,
}

/// `POST /followed-equities` on success.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FollowCreated {
    pub instrument_id: String,
    /// It was already followed; nothing changed.
    #[serde(default)]
    pub existing: bool,
}

/// One followed equity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FollowedEquity {
    pub instrument_id: String,
    pub followed_by: String,
    /// [`reason`] constants.
    pub reason: String,
    /// RFC 3339.
    pub followed_at: String,
    /// [`history_state`] constants.
    pub history_state: String,
}

/// `GET /followed-equities`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FollowedList {
    pub equities: Vec<FollowedEquity>,
    /// The most the set may hold.
    pub cap: u32,
}

/// One `GET /universe/search` result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UniverseHit {
    pub instrument_id: String,
    /// The vendor symbol (`BRK.B`, `BTC/USD`).
    pub symbol: String,
    /// `us_equity` or `crypto`.
    pub asset_class: String,
    /// The listing venue (`NASDAQ`, `NYSE`, ...); none for crypto.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange: Option<String>,
    /// The vendor's security type (`CS`, `ETF`, ...), as sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_tier: Option<String>,
    /// Mean daily volume over 20 sessions, a decimal string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adv20: Option<String>,
    /// [`status`] constants.
    pub status: String,
    /// Set when `status` is `followed`: [`history_state`] constants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_state: Option<String>,
}

/// `GET /universe/search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UniverseSearch {
    /// The query as searched: trimmed and uppercased.
    pub query: String,
    pub hits: Vec<UniverseHit>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg() -> Registry {
        Registry::load_default().unwrap()
    }

    #[test]
    fn a_stock_symbol_or_id_in_any_case_becomes_its_id() {
        let r = reg();
        for raw in ["NVDA", "nvda", " NVDA.US ", "nvda.us"] {
            assert_eq!(check_follow(&r, raw), Ok("NVDA.US".into()), "{raw:?}");
        }
        assert_eq!(check_follow(&r, "brk.b"), Ok("BRK.B.US".into()));
    }

    /// The registry's instruments are already streamed and tradable.
    #[test]
    fn a_registry_instrument_is_refused_whatever_its_spelling() {
        let r = reg();
        for raw in ["AAPL", "aapl", "AAPL.US", "BTC-USD.X", "btc-usd.x"] {
            assert_eq!(
                check_follow(&r, raw).unwrap_err().code,
                refusal::IN_REGISTRY,
                "{raw:?}"
            );
        }
    }

    /// `BTCUSD` is a crypto pair's order-stream symbol, not a stock.
    #[test]
    fn a_symbol_a_crypto_pair_owns_is_not_an_equity() {
        let r = reg();
        assert_eq!(
            check_follow(&r, "BTCUSD").unwrap_err().code,
            refusal::NOT_AN_EQUITY
        );
    }

    /// A crypto instrument id outside the registry is not a stock, even one
    /// whose spelling would pass for a share class (`DOGEUSD.X` like `BRK.B`).
    #[test]
    fn a_crypto_instrument_id_is_not_an_equity() {
        let r = reg();
        for raw in ["DOGEUSD.X", "nope.x", "SOL-USD.X"] {
            assert_eq!(
                check_follow(&r, raw).unwrap_err().code,
                refusal::NOT_AN_EQUITY,
                "{raw:?}"
            );
        }
        assert_eq!(check_follow(&r, "BRK.B").unwrap(), "BRK.B.US");
    }

    #[test]
    fn what_is_not_a_stock_symbol_is_malformed() {
        let r = reg();
        for raw in ["", "  ", "NV DA", "NVDA.", "TOOLONGSYMBOL", "BTC/USD", "N1"] {
            assert_eq!(
                check_follow(&r, raw).unwrap_err().code,
                refusal::MALFORMED,
                "{raw:?}"
            );
        }
    }

    #[test]
    fn the_refusal_names_what_was_given() {
        let e = check_follow(&reg(), "NV DA").unwrap_err();
        assert!(e.message.contains("NV DA"), "{}", e.message);
    }
}
