//! Loading a trade idea into the order ticket (PLAN B9, DECISIONS 21). Pure:
//! the screen renders these results, and nothing here talks to the network.
//!
//! The idea only FILLS the form. The operator chooses the size, reviews it in
//! the ordinary ticket and submits it themselves; core-api runs every risk
//! gate on that order exactly as on any other. The idea id rides along as
//! metadata so core-api can link the order and mark the idea submitted.

use std::str::FromStr;

use rust_decimal::{Decimal, RoundingStrategy};

use crate::api::IdeaView;
use crate::order::ticket::{typed_instrument_id, InstrumentChoice, OrderDraft, SizeMode};

/// The levels core-api's own gate passed. Only these columns are used: they
/// are written solely from core-api's Pass verdict, so a loaded idea never
/// carries levels the gate has not checked. The committee's raw JSON (which
/// a rejected idea keeps) is deliberately not a fallback here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeaLevels {
    pub long: bool,
    pub entry: Decimal,
    pub stop: Decimal,
    pub target: Decimal,
}

/// Why an idea cannot be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotLoadable {
    /// Only `analyzed` and `loaded` ideas passed the gate and are still live.
    Status(String),
    MissingLevels,
}

impl std::fmt::Display for NotLoadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotLoadable::Status(s) => {
                write!(f, "this idea is {s}; only an analyzed idea can be loaded")
            }
            NotLoadable::MissingLevels => {
                write!(f, "this idea has no checked entry, stop and target")
            }
        }
    }
}

fn dec(v: &Option<String>) -> Option<Decimal> {
    Decimal::from_str(v.as_deref()?.trim())
        .ok()
        .filter(|d| *d > Decimal::ZERO)
}

pub fn levels(v: &IdeaView) -> Result<IdeaLevels, NotLoadable> {
    if !matches!(v.effective_status.as_str(), "analyzed" | "loaded") {
        return Err(NotLoadable::Status(v.effective_status.clone()));
    }
    let long = match v.direction.as_deref() {
        Some("long") => true,
        Some("short") => false,
        _ => return Err(NotLoadable::MissingLevels),
    };
    match (dec(&v.entry_px), dec(&v.stop_px), dec(&v.target_px)) {
        (Some(entry), Some(stop), Some(target)) => Ok(IdeaLevels {
            long,
            entry,
            stop,
            target,
        }),
        _ => Err(NotLoadable::MissingLevels),
    }
}

/// Whole shares a dollar amount buys at the idea's entry, rounded down. A
/// bracket order needs a share quantity (the broker refuses notional
/// brackets), which is why the ticket converts rather than sending dollars.
pub fn shares_for_dollars(dollars: &str, entry: Decimal) -> Result<Decimal, &'static str> {
    let d = Decimal::from_str(dollars.trim()).map_err(|_| "enter a dollar amount")?;
    if d <= Decimal::ZERO {
        return Err("the amount must be positive");
    }
    if entry <= Decimal::ZERO {
        return Err("the idea has no entry price");
    }
    let shares = (d / entry).round_dp_with_strategy(0, RoundingStrategy::ToZero);
    if shares < Decimal::ONE {
        return Err("that amount buys less than one share at the entry price");
    }
    Ok(shares)
}

/// The ticket draft an idea fills: a limit entry at the idea's entry price
/// with a bracket at its stop and target, day TIF, sized in shares.
pub fn seed_draft(
    v: &IdeaView,
    l: &IdeaLevels,
    choices: &[InstrumentChoice],
    shares: Option<Decimal>,
) -> OrderDraft {
    let mut d = OrderDraft::blank(&typed_instrument_id(choices, &v.symbol));
    d.side = if l.long { "buy" } else { "sell" }.into();
    d.order_type = "limit".into();
    d.limit_price = l.entry.to_string();
    d.bracket = true;
    d.take_profit_price = l.target.to_string();
    d.stop_loss_price = l.stop.to_string();
    d.size_mode = SizeMode::Qty;
    d.size = shares.map(|s| s.to_string()).unwrap_or_default();
    d.requested_tif = "day".into();
    d
}

/// Whether an order should carry the idea link: only while it is still for
/// the idea's instrument. An operator who loads an idea and then switches
/// the ticket to another symbol is no longer trading that idea.
pub fn link_applies(
    choices: &[InstrumentChoice],
    idea_symbol: &str,
    request_instrument_id: &str,
) -> bool {
    typed_instrument_id(choices, idea_symbol) == request_instrument_id
}

/// How the live price compares with the idea's entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PriceCheck {
    /// No live quote for this instrument on this page (for example, an
    /// equity outside the registry, which the live feed does not carry).
    NoLivePrice,
    /// Within the gate's entry band; `pct` is the signed move from entry.
    WithinBand { live: Decimal, pct: Decimal },
    /// Beyond the band: core-api's gate would no longer accept this entry
    /// against today's price.
    BeyondBand {
        live: Decimal,
        pct: Decimal,
        band: Decimal,
    },
}

/// The entry band the idea gate enforces (percent), from the gate's own
/// defaults so the warning and the gate cannot disagree.
pub fn entry_band_pct() -> Decimal {
    trade_idea::IdeaGateConfig::default().entry_band_pct
}

pub fn price_check(entry: Decimal, live: Option<Decimal>) -> PriceCheck {
    let Some(live) = live.filter(|p| *p > Decimal::ZERO) else {
        return PriceCheck::NoLivePrice;
    };
    let pct = ((live - entry) / entry * Decimal::from(100)).round_dp(2);
    let band = entry_band_pct();
    if pct.abs() > band {
        PriceCheck::BeyondBand { live, pct, band }
    } else {
        PriceCheck::WithinBand { live, pct }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::order::ticket::{instrument_choices, validate_draft};
    use rust_decimal_macros::dec;

    fn idea(status: &str, direction: &str, entry: &str, stop: &str, target: &str) -> IdeaView {
        IdeaView {
            id: "idea_00000000000000000000000000000001".into(),
            symbol: "F".into(),
            origin: "scan".into(),
            status: status.into(),
            effective_status: status.into(),
            status_reason: None,
            attempts: 1,
            direction_hint: None,
            direction: Some(direction.into()),
            rating: Some("BUY".into()),
            entry_px: Some(entry.into()),
            stop_px: Some(stop.into()),
            target_px: Some(target.into()),
            reference_px: Some("12.00".into()),
            idea: None,
            gate: None,
            expires_at: "2026-10-02T20:00:00Z".into(),
            created_at: "2026-10-01T21:00:00Z".into(),
            requested_by: None,
            scan_date: None,
            rank_score: None,
            rank_facts: None,
            loaded_at: None,
            submitted_at: None,
            decided_at: None,
        }
    }

    #[test]
    fn only_analyzed_or_loaded_ideas_with_checked_levels_load() {
        let ok = idea("analyzed", "long", "12.00", "11.40", "13.20");
        assert_eq!(
            levels(&ok).unwrap(),
            IdeaLevels {
                long: true,
                entry: dec!(12.00),
                stop: dec!(11.40),
                target: dec!(13.20)
            }
        );
        assert!(levels(&idea("loaded", "short", "12", "12.6", "10.8")).is_ok());
        for s in ["rejected", "submitted", "expired", "pending", "dismissed"] {
            assert!(
                matches!(
                    levels(&idea(s, "long", "12", "11", "14")),
                    Err(NotLoadable::Status(_))
                ),
                "{s}"
            );
        }
        let mut no_stop = ok.clone();
        no_stop.stop_px = None;
        assert_eq!(levels(&no_stop), Err(NotLoadable::MissingLevels));
        let mut no_dir = ok;
        no_dir.direction = None;
        assert_eq!(levels(&no_dir), Err(NotLoadable::MissingLevels));
    }

    #[test]
    fn dollars_become_whole_shares_rounded_down() {
        assert_eq!(shares_for_dollars("1000", dec!(12.00)), Ok(dec!(83)));
        assert_eq!(shares_for_dollars(" 12 ", dec!(12.00)), Ok(dec!(1)));
        assert!(shares_for_dollars("11.99", dec!(12.00)).is_err());
        assert!(shares_for_dollars("0", dec!(12)).is_err());
        assert!(shares_for_dollars("-5", dec!(12)).is_err());
        assert!(shares_for_dollars("abc", dec!(12)).is_err());
    }

    #[test]
    fn a_long_idea_fills_a_valid_bracket_draft() {
        let choices = instrument_choices();
        let v = idea("analyzed", "long", "12.00", "11.40", "13.20");
        let l = levels(&v).unwrap();
        let d = seed_draft(&v, &l, &choices, Some(dec!(83)));
        assert_eq!(d.instrument_id, "F.US");
        assert_eq!((d.side.as_str(), d.order_type.as_str()), ("buy", "limit"));
        assert!(d.bracket);
        assert_eq!(
            (
                d.limit_price.as_str(),
                d.stop_loss_price.as_str(),
                d.take_profit_price.as_str()
            ),
            ("12.00", "11.40", "13.20")
        );
        assert_eq!(d.size, "83");
        assert!(
            validate_draft(&d, &choices).is_empty(),
            "{:?}",
            validate_draft(&d, &choices)
        );
    }

    #[test]
    fn a_short_idea_fills_a_sell_bracket_and_validates() {
        let choices = instrument_choices();
        let v = idea("analyzed", "short", "12.00", "12.60", "10.80");
        let d = seed_draft(&v, &levels(&v).unwrap(), &choices, Some(dec!(10)));
        assert_eq!(d.side, "sell");
        assert!(
            validate_draft(&d, &choices).is_empty(),
            "{:?}",
            validate_draft(&d, &choices)
        );
    }

    #[test]
    fn without_a_size_the_draft_does_not_validate() {
        let choices = instrument_choices();
        let v = idea("analyzed", "long", "12.00", "11.40", "13.20");
        let d = seed_draft(&v, &levels(&v).unwrap(), &choices, None);
        assert!(!validate_draft(&d, &choices).is_empty());
    }

    #[test]
    fn the_link_follows_the_instrument() {
        let choices = instrument_choices();
        assert!(link_applies(&choices, "F", "F.US"));
        assert!(link_applies(&choices, "AAPL", "AAPL.US"));
        assert!(!link_applies(&choices, "F", "GM.US"));
    }

    #[test]
    fn price_check_uses_the_gates_entry_band() {
        assert_eq!(entry_band_pct(), dec!(5));
        assert_eq!(price_check(dec!(100), None), PriceCheck::NoLivePrice);
        assert_eq!(
            price_check(dec!(100), Some(dec!(0))),
            PriceCheck::NoLivePrice
        );
        assert_eq!(
            price_check(dec!(100), Some(dec!(103))),
            PriceCheck::WithinBand {
                live: dec!(103),
                pct: dec!(3.00)
            }
        );
        assert_eq!(
            price_check(dec!(100), Some(dec!(94))),
            PriceCheck::BeyondBand {
                live: dec!(94),
                pct: dec!(-6.00),
                band: dec!(5)
            }
        );
    }
}
