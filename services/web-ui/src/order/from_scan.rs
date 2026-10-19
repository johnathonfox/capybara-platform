//! A scanner row filling the order ticket (#230). Pure: the scanner screen
//! links with [`ScanPrefill`], and the trading screen turns the link into a
//! draft with [`draft`].
//!
//! The row only FILLS the form (CLAUDE.md principle 1; DECISIONS 21 set the
//! pattern for trade ideas). The operator chooses the size, checks the
//! protection the ticket defaults to, reviews the order in the ordinary
//! ticket and submits it themselves; core-api runs every risk gate on it as
//! on any other order.
//!
//! The scanner's symbols are vendor tickers, not instrument ids. A row names
//! a US equity the ticket can trade only as its synthetic `SYM.US` id
//! (DECISIONS 20, human-submitted orders only), resolved through the
//! ticket's own lookup ([`resolve_choice`]). Nothing here invents another.

use std::str::FromStr;

use rust_decimal::{Decimal, RoundingStrategy};

use contracts::registry::AssetClass;

use crate::order::ticket::{resolve_choice, InstrumentChoice, OrderDraft};

/// What a scanner row link carries: the vendor symbol, the side and the
/// limit price, all as they appear in the URL, so a reload keeps the link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanPrefill {
    pub symbol: String,
    pub side: String,
    pub limit: String,
}

/// Why a link cannot fill the ticket. Shown as text, never as HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// Not a US stock symbol the ticket can name as `SYM.US`.
    NotAnEquity(String),
    Side(String),
    Limit(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::NotAnEquity(s) => write!(
                f,
                "{s} is not a US stock symbol the ticket can trade, so it cannot be loaded"
            ),
            Refused::Side(s) => write!(f, "\"{s}\" is not a side (buy or sell)"),
            Refused::Limit(s) => write!(f, "\"{s}\" is not a positive price"),
        }
    }
}

/// The instrument a scanner symbol names in the ticket: its `SYM.US` id, or
/// the registry instrument that owns it (`AAPL` is `AAPL.US`). Refused for a
/// symbol outside the order path's grammar and for one a crypto pair owns.
pub fn instrument(choices: &[InstrumentChoice], symbol: &str) -> Result<InstrumentChoice, Refused> {
    let refused = || Refused::NotAnEquity(symbol.trim().to_string());
    let normalized = crate::ideas::normalize_symbol(symbol).ok_or_else(refused)?;
    let id = contracts::registry::synthetic_equity_id(&normalized).ok_or_else(refused)?;
    // A guard, not a branch any symbol reaches today: a `.US` id is a stock
    // (the registry gives a crypto pair's symbol no synthetic id). It keeps a
    // registry change from filling the ticket with anything else.
    resolve_choice(choices, &id)
        .filter(|c| c.asset_class == AssetClass::UsEquity)
        .ok_or_else(refused)
}

/// The draft a link fills: a day limit order at the row's last price, on the
/// tick ([`on_tick`]), for the resolved instrument, everything else as a new
/// ticket has it. Size is left empty for the operator and extended hours is
/// off, as on every new ticket. It names no protection, so the ticket gives
/// it its default (`components::order_ticket::default_protection`: a bracket
/// where the order can carry one, with levels filled in).
pub fn draft(choices: &[InstrumentChoice], p: &ScanPrefill) -> Result<OrderDraft, Refused> {
    let choice = instrument(choices, &p.symbol)?;
    let buy = match p.side.as_str() {
        "buy" => true,
        "sell" => false,
        other => return Err(Refused::Side(other.to_string())),
    };
    let limit = Decimal::from_str(p.limit.trim())
        .ok()
        .and_then(|px| on_tick(px, buy))
        .ok_or_else(|| Refused::Limit(p.limit.clone()))?;
    let mut d = OrderDraft::blank(&choice.id);
    d.side = p.side.clone();
    d.order_type = "limit".into();
    d.limit_price = limit.to_string();
    Ok(d)
}

/// `px` onto the US equity tick (a cent, a hundredth of a cent under $1),
/// never at a worse price for the side: a buy rounds down, a sell up.
///
/// A last price is often a sub-penny print (`352.4601`), and Alpaca refuses a
/// limit off the tick outright (`42210000`, `bot-runtime/src/sink.rs`); the
/// ticket does not check it. `None` unless the result is a positive price.
fn on_tick(px: Decimal, buy: bool) -> Option<Decimal> {
    let dp = if px >= Decimal::ONE { 2 } else { 4 };
    let strategy = if buy {
        RoundingStrategy::ToNegativeInfinity
    } else {
        RoundingStrategy::ToPositiveInfinity
    };
    Some(px.round_dp_with_strategy(dp, strategy).normalize()).filter(|d| *d > Decimal::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::order::ticket::instrument_choices;

    fn link(symbol: &str, side: &str, limit: &str) -> ScanPrefill {
        ScanPrefill {
            symbol: symbol.into(),
            side: side.into(),
            limit: limit.into(),
        }
    }

    #[test]
    fn a_row_fills_a_day_limit_at_its_last_price_and_nothing_else() {
        let d = draft(&instrument_choices(), &link("TSLA", "buy", "352.46")).unwrap();

        assert_eq!(d.instrument_id, "TSLA.US");
        assert_eq!(d.side, "buy");
        assert_eq!(d.order_type, "limit");
        assert_eq!(d.limit_price, "352.46");
        assert_eq!(d.requested_tif, "day");
        // The operator's to choose, as on every new ticket.
        assert_eq!(d.size, "");
        assert!(!d.bracket && !d.stop_only && !d.post_fill_stop);
        assert!(!d.extended_hours);
    }

    /// A registry equity resolves to its registry id, the same one the
    /// ticket's own box would.
    #[test]
    fn a_registry_equity_resolves_to_its_registry_id() {
        let d = draft(&instrument_choices(), &link("AAPL", "sell", "342.62")).unwrap();
        assert_eq!(d.instrument_id, "AAPL.US");
        assert_eq!(d.side, "sell");
    }

    #[test]
    fn a_share_class_symbol_keeps_its_dot() {
        let d = draft(&instrument_choices(), &link("BRK.B", "buy", "500")).unwrap();
        assert_eq!(d.instrument_id, "BRK.B.US");
    }

    /// A symbol a crypto pair owns is not a stock, and one outside the
    /// order path's grammar names nothing the ticket can trade.
    #[test]
    fn a_symbol_the_ticket_cannot_name_as_a_stock_is_refused() {
        let choices = instrument_choices();
        for s in ["BTCUSD", "", "AB CD", "TOOLONGSYMBOL"] {
            assert!(
                matches!(
                    draft(&choices, &link(s, "buy", "1")),
                    Err(Refused::NotAnEquity(_))
                ),
                "{s:?}"
            );
        }
    }

    /// The link is in the URL, so its side and price are caller input.
    #[test]
    fn a_side_or_price_that_is_not_one_is_refused() {
        let choices = instrument_choices();
        assert_eq!(
            draft(&choices, &link("TSLA", "short", "1")),
            Err(Refused::Side("short".into()))
        );
        for bad in ["0", "-1", "abc", ""] {
            assert!(
                matches!(
                    draft(&choices, &link("TSLA", "buy", bad)),
                    Err(Refused::Limit(_))
                ),
                "{bad:?}"
            );
        }
    }

    /// A sub-penny last price would be refused at Alpaca as a limit, so it
    /// goes onto the tick, never at a worse price for the side.
    #[test]
    fn a_sub_penny_last_lands_on_the_tick_in_the_sides_favour() {
        let choices = instrument_choices();
        let px = |side, limit| {
            draft(&choices, &link("TSLA", side, limit))
                .unwrap()
                .limit_price
        };
        assert_eq!(px("buy", "352.4601"), "352.46");
        assert_eq!(px("sell", "352.4601"), "352.47");
        assert_eq!(px("buy", "352.5"), "352.5", "already on the tick");
        // Under $1 the tick is a hundredth of a cent.
        assert_eq!(px("buy", "0.123456"), "0.1234");
        assert_eq!(px("sell", "0.123456"), "0.1235");
        assert_eq!(px("sell", "0.99999"), "1");
        for (side, limit) in [
            ("buy", "352.4601"),
            ("sell", "0.123456"),
            ("sell", "0.99999"),
        ] {
            let p = Decimal::from_str(&px(side, limit)).unwrap();
            assert!(trade_idea::tick_ok(p), "{side} {limit} -> {p}");
        }
        // Rounded down to nothing is not a price.
        assert_eq!(
            draft(&choices, &link("TSLA", "buy", "0.00001")),
            Err(Refused::Limit("0.00001".into()))
        );
    }

    #[test]
    fn the_refusal_names_what_was_given() {
        let r = draft(&instrument_choices(), &link("BTCUSD", "buy", "1")).unwrap_err();
        assert!(r.to_string().contains("BTCUSD"), "{r}");
    }
}
