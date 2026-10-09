//! The ticket's "Suggest levels" for a bracket (operator, 2026-10-09:
//! "for bracket orders, is it possible to send it to the trading analyst to
//! get pricing recommendations for stoploss/take profit"; rule-based first).
//!
//! Pure: what to ask core-api (`GET /market/levels`), whether an answer still
//! fits the ticket, and what using it changes. Using it fills the take-profit
//! and stop-loss fields and nothing else, and only while the instrument, side
//! and entry are the ones it was asked for. The operator's own Review and
//! Submit still send the order; Review recomputes the reward/risk from the
//! prices on the ticket, whatever filled them.

use rust_decimal::Decimal;

use crate::api::LevelsView;
use crate::order::ticket::{resolve_choice, InstrumentChoice, OrderDraft};
use contracts::registry::AssetClass;

/// What a suggestion is asked for: everything it depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelsAsk {
    pub instrument_id: String,
    pub side: String,
    pub entry: Decimal,
}

/// Why the ticket cannot ask yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoAsk {
    NotBracket,
    Unresolved,
    NotAnEquity,
    NoEntry,
    BadEntry,
}

impl NoAsk {
    pub fn hint(self) -> &'static str {
        match self {
            NoAsk::NotBracket => "Suggested levels are for a bracket order.",
            NoAsk::Unresolved => "Pick an instrument to get suggested levels.",
            NoAsk::NotAnEquity => "Suggested levels are for US stocks.",
            NoAsk::NoEntry => {
                "Set a limit (or stop) price to get suggested levels: a market order names no entry."
            }
            NoAsk::BadEntry => "The entry price is not a valid price.",
        }
    }
}

/// The ask the ticket's draft makes, or why it makes none. The entry is the
/// price the order names: the limit price for a limit, the stop price for a
/// stop, and for a stop-limit the end of its fill range nearest the stop
/// (the trigger or the limit, whichever is lower for a buy, higher for a
/// sell), the rule core-api's `protective_stop_refusal` and the ticket's
/// stop checks measure a stop from. A stop measured from the far end could
/// land inside the fill range. No price is invented for a market order.
pub fn ask_from(d: &OrderDraft, choices: &[InstrumentChoice]) -> Result<LevelsAsk, NoAsk> {
    use crate::order::geometry::parse_money;
    if !d.bracket {
        return Err(NoAsk::NotBracket);
    }
    let choice = resolve_choice(choices, &d.instrument_id).ok_or(NoAsk::Unresolved)?;
    if choice.asset_class != AssetClass::UsEquity {
        return Err(NoAsk::NotAnEquity);
    }
    let side = match d.side.as_str() {
        "buy" | "sell" => d.side.clone(),
        _ => return Err(NoAsk::BadEntry),
    };
    let (limit, stop) = (d.limit_price.trim(), d.stop_price.trim());
    let raws: &[&str] = match d.order_type.as_str() {
        "limit" => &[limit],
        "stop" => &[stop],
        "stop_limit" => &[stop, limit],
        _ => &[],
    };
    if raws.is_empty() || raws.iter().any(|r| r.is_empty()) {
        return Err(NoAsk::NoEntry);
    }
    let prices: Option<Vec<Decimal>> = raws.iter().map(|r| parse_money(r)).collect();
    let entry = prices
        .and_then(|p| {
            if side == "buy" {
                p.into_iter().min()
            } else {
                p.into_iter().max()
            }
        })
        .filter(|e| *e > Decimal::ZERO && trade_idea::tick_ok(*e))
        .ok_or(NoAsk::BadEntry)?;
    Ok(LevelsAsk {
        instrument_id: choice.id,
        side,
        entry: entry.normalize(),
    })
}

/// Whether an answer asked as `asked` still fits the draft.
pub fn still_applies(d: &OrderDraft, choices: &[InstrumentChoice], asked: &LevelsAsk) -> bool {
    ask_from(d, choices).as_ref() == Ok(asked)
}

/// The draft with the suggestion's take-profit and stop-loss, and every other
/// field as it was. `None` when the answer carries no levels, or was asked
/// for something the draft no longer is.
pub fn apply(
    d: &OrderDraft,
    choices: &[InstrumentChoice],
    asked: &LevelsAsk,
    v: &LevelsView,
) -> Option<OrderDraft> {
    if !v.available || !still_applies(d, choices, asked) || v.instrument_id != asked.instrument_id {
        return None;
    }
    let (Some(stop), Some(target)) = (v.stop.clone(), v.target.clone()) else {
        return None;
    };
    if limit_conflicts(d, &asked.side, &stop) {
        return None;
    }
    let mut out = d.clone();
    out.take_profit_price = target;
    out.stop_loss_price = stop;
    Some(out)
}

/// Whether the ticket's stop-loss limit would sit on the wrong side of
/// `stop`: above it for a buy's protective sell, below it for a sell's
/// protective buy. Triggered, such a leg rests a limit away from the market
/// and does not fill. "Use these levels" never writes the limit, so it
/// refuses instead and the operator clears or moves the limit first.
pub fn limit_conflicts(d: &OrderDraft, side: &str, stop: &str) -> bool {
    let limit = d.stop_loss_limit_price.trim();
    if limit.is_empty() {
        return false;
    }
    match (
        crate::order::geometry::parse_money(limit),
        crate::order::geometry::parse_money(stop.trim()),
    ) {
        (Some(l), Some(s)) => match side {
            "buy" => l > s,
            "sell" => l < s,
            _ => true,
        },
        _ => true,
    }
}

fn feed_word(v: &LevelsView) -> String {
    match (v.bars_feed.as_deref(), v.bars_feed_refused.as_deref()) {
        (_, Some(refused)) => format!(
            "account-default-feed ({} refused)",
            refused.to_ascii_uppercase()
        ),
        (Some(feed), None) => feed.to_ascii_uppercase(),
        (None, None) => "account-default-feed".to_string(),
    }
}

/// The lines the panel shows for an answer with levels.
pub fn summary(v: &LevelsView) -> Vec<String> {
    let mut lines = Vec::new();
    let atr = v.atr14.as_deref().unwrap_or("—");
    let through = v
        .bars_through
        .as_deref()
        .map(|d| format!(" through {d}"))
        .unwrap_or_default();
    lines.push(format!(
        "ATR(14) {atr} from {} {} daily bars{through}.",
        v.bars_used,
        feed_word(v)
    ));
    let side_word = if v.side == "sell" { "above" } else { "below" };
    lines.push(format!(
        "Stop {}× ATR {side_word} your {} entry; target {}× the risk.",
        v.atr_mult, v.entry, v.reward_mult
    ));
    if let Some(g) = &v.gap {
        let p99 = g
            .p99_pct
            .as_deref()
            .map(|p| format!(", 1% at or above {p}%"))
            .unwrap_or_default();
        lines.push(format!(
            "Overnight gaps over {} nights: 1% opened at or below {}%{p99}.",
            g.sample_count, g.p1_pct
        ));
    }
    lines
}

/// The warning shown when a 1%-tail overnight gap is farther than the stop.
pub fn gap_warning(v: &LevelsView) -> Option<String> {
    if !v.gap_wider_than_stop {
        return None;
    }
    let dist = v.stop_distance_pct.as_deref().unwrap_or("?");
    Some(format!(
        "A 1%-tail overnight gap is wider than this stop ({dist}% from the entry): an open past it fills the stop at the open, not at its price."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::order::ticket::instrument_choices;

    fn bracket_limit(id: &str, side: &str, limit: &str) -> OrderDraft {
        let mut d = OrderDraft::blank(id);
        d.side = side.into();
        d.order_type = "limit".into();
        d.limit_price = limit.into();
        d.bracket = true;
        d.size = "1".into();
        d
    }

    fn view(stop: &str, target: &str) -> LevelsView {
        LevelsView {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            entry: "338.2".into(),
            available: true,
            atr14: Some("4.123".into()),
            bars_used: 80,
            bars_through: Some("2026-10-08".into()),
            bars_feed: Some("sip".into()),
            atr_mult: "1".into(),
            reward_mult: "2".into(),
            stop: Some(stop.into()),
            target: Some(target.into()),
            risk_reward: Some("2".into()),
            stop_distance_pct: Some("1.22".into()),
            ..LevelsView::default()
        }
    }

    #[test]
    fn the_ask_is_the_review_panels_entry_and_nothing_is_invented() {
        let c = instrument_choices();
        let d = bracket_limit("AAPL.US", "buy", " 338.20 ");
        assert_eq!(
            ask_from(&d, &c),
            Ok(LevelsAsk {
                instrument_id: "AAPL.US".into(),
                side: "buy".into(),
                entry: "338.2".parse().unwrap(),
            })
        );
        let mut stop = d.clone();
        stop.order_type = "stop".into();
        stop.stop_price = "340".into();
        assert_eq!(ask_from(&stop, &c).unwrap().entry, Decimal::from(340));
        // A stop-limit asks from the end of its fill range nearest the stop.
        let mut buy_sl = d.clone();
        buy_sl.order_type = "stop_limit".into();
        buy_sl.stop_price = "100".into();
        buy_sl.limit_price = "101".into();
        assert_eq!(ask_from(&buy_sl, &c).unwrap().entry, Decimal::from(100));
        let mut sell_sl = buy_sl.clone();
        sell_sl.side = "sell".into();
        sell_sl.limit_price = "99".into();
        assert_eq!(ask_from(&sell_sl, &c).unwrap().entry, Decimal::from(100));
        let mut half = buy_sl.clone();
        half.limit_price = String::new();
        assert_eq!(ask_from(&half, &c), Err(NoAsk::NoEntry));
        // Either end moving makes an earlier answer stale.
        let asked = ask_from(&buy_sl, &c).unwrap();
        let mut moved_limit = buy_sl.clone();
        moved_limit.limit_price = "100.50".into();
        assert!(still_applies(&moved_limit, &c, &asked));
        moved_limit.limit_price = "99.50".into();
        assert!(!still_applies(&moved_limit, &c, &asked));
        let mut market = d.clone();
        market.order_type = "market".into();
        assert_eq!(ask_from(&market, &c), Err(NoAsk::NoEntry));
        let mut plain = d.clone();
        plain.bracket = false;
        assert_eq!(ask_from(&plain, &c), Err(NoAsk::NotBracket));
        for bad in ["338.205", "0", "-1", "abc"] {
            assert_eq!(
                ask_from(&bracket_limit("AAPL.US", "buy", bad), &c),
                Err(NoAsk::BadEntry),
                "{bad}"
            );
        }
        assert_eq!(
            ask_from(&bracket_limit("BTC-USD.X", "buy", "60000"), &c),
            Err(NoAsk::NotAnEquity)
        );
        assert_eq!(
            ask_from(&bracket_limit("AAP", "buy", "10"), &c),
            Err(NoAsk::Unresolved)
        );
        // A stock outside the registry is asked for under its SYM.US id.
        assert_eq!(
            ask_from(&bracket_limit("F.US", "sell", "12.34"), &c)
                .unwrap()
                .instrument_id,
            "F.US"
        );
    }

    #[test]
    fn using_a_suggestion_changes_only_take_profit_and_stop_loss() {
        let c = instrument_choices();
        let d = bracket_limit("AAPL.US", "buy", "338.20");
        let asked = ask_from(&d, &c).unwrap();
        let out = apply(&d, &c, &asked, &view("334.07", "346.46")).unwrap();
        assert_eq!(out.take_profit_price, "346.46");
        assert_eq!(out.stop_loss_price, "334.07");
        let mut back = out.clone();
        back.take_profit_price = d.take_profit_price.clone();
        back.stop_loss_price = d.stop_loss_price.clone();
        assert_eq!(back, d, "nothing else moved");
    }

    #[test]
    fn a_stop_loss_limit_on_the_wrong_side_of_the_new_stop_is_not_overridden() {
        let c = instrument_choices();
        let mut d = bracket_limit("AAPL.US", "buy", "338.20");
        d.stop_loss_price = "336.00".into();
        d.stop_loss_limit_price = "335.80".into();
        let asked = ask_from(&d, &c).unwrap();
        let v = view("334.07", "346.46");
        // 335.80 above a sell stop at 334.07: the leg could not fill.
        assert!(limit_conflicts(&d, "buy", "334.07"));
        assert_eq!(apply(&d, &c, &asked, &v), None);
        // At or below the new stop, or no limit at all, it applies.
        d.stop_loss_limit_price = "333.90".into();
        assert!(apply(&d, &c, &asked, &v).is_some());
        d.stop_loss_limit_price = " ".into();
        assert!(apply(&d, &c, &asked, &v).is_some());
        // A short's protective buy: its limit must not sit below the stop.
        let mut s = bracket_limit("AAPL.US", "sell", "338.20");
        s.stop_loss_limit_price = "340.00".into();
        assert!(limit_conflicts(&s, "sell", "342.33"));
        assert!(!limit_conflicts(&s, "sell", "339.50"));
    }

    #[test]
    fn an_answer_for_another_entry_side_or_instrument_is_not_used() {
        let c = instrument_choices();
        let d = bracket_limit("AAPL.US", "buy", "338.20");
        let asked = ask_from(&d, &c).unwrap();
        let v = view("334.07", "346.46");
        let mut moved = d.clone();
        moved.limit_price = "338.10".into();
        assert!(!still_applies(&moved, &c, &asked));
        assert_eq!(apply(&moved, &c, &asked, &v), None);
        let mut flipped = d.clone();
        flipped.side = "sell".into();
        assert_eq!(apply(&flipped, &c, &asked, &v), None);
        let mut other = d.clone();
        other.instrument_id = "SPY.US".into();
        assert_eq!(apply(&other, &c, &asked, &v), None);
        // The same price written differently is the same ask.
        let mut same = d.clone();
        same.limit_price = "338.2".into();
        assert!(still_applies(&same, &c, &asked));
        // No levels in the answer: nothing to use.
        let none = LevelsView {
            available: false,
            unavailable_reason: Some("only 9 completed daily bars (15 needed)".into()),
            ..view("1", "2")
        };
        assert_eq!(apply(&d, &c, &asked, &none), None);
    }

    #[test]
    fn the_summary_names_its_bars_multiples_and_gap_tail() {
        let mut v = view("334.07", "346.46");
        v.gap = Some(crate::api::LevelsGap {
            p1_pct: "-3.1".into(),
            p99_pct: Some("2.8".into()),
            sample_count: 752,
        });
        v.gap_wider_than_stop = true;
        let lines = summary(&v);
        assert_eq!(
            lines[0],
            "ATR(14) 4.123 from 80 SIP daily bars through 2026-10-08."
        );
        assert_eq!(
            lines[1],
            "Stop 1× ATR below your 338.2 entry; target 2× the risk."
        );
        assert!(lines[2].contains("752 nights") && lines[2].contains("-3.1%"));
        assert!(gap_warning(&v).unwrap().contains("1.22%"));
        v.bars_feed = None;
        v.bars_feed_refused = Some("sip".into());
        assert!(summary(&v)[0].contains("account-default-feed (SIP refused)"));
    }
}
