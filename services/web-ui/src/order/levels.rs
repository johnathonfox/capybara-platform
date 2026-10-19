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
//!
//! A market order names no price, so its levels are measured from the touch
//! it would fill against: the ask for a buy, the bid for a sell, the price
//! core-api's gap gate prices a market entry at (F-22). That reference is
//! taken when asked and kept: a quote that moves on does not make the answer
//! stale, and "Suggest levels" measures again from the touch then (operator
//! request 2026-10-19: a bracket by default, its levels filled in).

use rust_decimal::Decimal;

use crate::api::{LevelsView, MarketQuoteView};
use crate::order::ticket::{resolve_choice, InstrumentChoice, OrderDraft};
use contracts::registry::AssetClass;

/// How long an ask must hold still before the ticket asks by itself: a price
/// being typed passes through several entries, each a paced bars read.
pub const LEVELS_SETTLE_MS: u32 = 700;

/// What a suggestion is asked for: everything it depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelsAsk {
    pub instrument_id: String,
    pub side: String,
    pub entry: Decimal,
    /// The entry is the quote's touch, taken when asked, because the order
    /// is a market order and names no price of its own.
    pub from_quote: bool,
}

/// Why the ticket cannot ask yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoAsk {
    NotBracket,
    Unresolved,
    NotAnEquity,
    NoEntry,
    BadEntry,
    /// A market order, and no usable quote yet to measure it from.
    NoQuote,
}

impl NoAsk {
    pub fn hint(self) -> &'static str {
        match self {
            NoAsk::NotBracket => "Suggested levels are for a bracket order.",
            NoAsk::Unresolved => "Pick an instrument to get suggested levels.",
            NoAsk::NotAnEquity => "Suggested levels are for US stocks.",
            NoAsk::NoEntry => "Set the order's price to get suggested levels.",
            NoAsk::BadEntry => "The entry price is not a valid price.",
            NoAsk::NoQuote => {
                "Waiting for a quote: a market order's levels are measured from the price it would fill at."
            }
        }
    }
}

/// The ask the ticket's draft makes, or why it makes none. The entry is the
/// price the order names: the limit price for a limit, the stop price for a
/// stop, and for a stop-limit the end of its fill range nearest the stop
/// (the trigger or the limit, whichever is lower for a buy, higher for a
/// sell), the rule core-api's `protective_stop_refusal` and the ticket's
/// stop checks measure a stop from. A stop measured from the far end could
/// land inside the fill range. A market order is measured from `quote`'s
/// touch on its side (the ask for a buy, the bid for a sell), and only from a
/// quote for the same instrument.
pub fn ask_from(
    d: &OrderDraft,
    choices: &[InstrumentChoice],
    quote: Option<&MarketQuoteView>,
) -> Result<LevelsAsk, NoAsk> {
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
    if d.order_type == "market" {
        let touch = quote
            .filter(|q| q.instrument_id == choice.id)
            .and_then(|q| {
                if side == "buy" {
                    q.ask.as_deref()
                } else {
                    q.bid.as_deref()
                }
            })
            .and_then(|p| parse_money(p.trim()))
            .filter(|p| *p > Decimal::ZERO && trade_idea::tick_ok(*p))
            .ok_or(NoAsk::NoQuote)?;
        return Ok(LevelsAsk {
            instrument_id: choice.id,
            side,
            entry: touch.normalize(),
            from_quote: true,
        });
    }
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
        from_quote: false,
    })
}

/// Whether an answer asked as `asked` still fits the draft. One measured from
/// the quote fits while the draft is still a market bracket on the same
/// instrument and side, wherever the quote has moved since.
pub fn still_applies(d: &OrderDraft, choices: &[InstrumentChoice], asked: &LevelsAsk) -> bool {
    if asked.from_quote {
        return d.bracket
            && d.order_type == "market"
            && d.side == asked.side
            && resolve_choice(choices, &d.instrument_id)
                .is_some_and(|c| c.id == asked.instrument_id);
    }
    ask_from(d, choices, None).as_ref() == Ok(asked)
}

/// The ask the ticket stands on now: `last`, the ask of the answer it holds,
/// while that still fits (so a market order's answer is not re-asked on every
/// quote), else a fresh one from the draft and `quote`.
pub fn current_ask(
    d: &OrderDraft,
    choices: &[InstrumentChoice],
    quote: Option<&MarketQuoteView>,
    last: Option<&LevelsAsk>,
) -> Result<LevelsAsk, NoAsk> {
    match last {
        Some(l) if still_applies(d, choices, l) => Ok(l.clone()),
        _ => ask_from(d, choices, quote),
    }
}

/// The take-profit and stop-loss the ticket filled in itself, and the
/// instrument and side it filled them for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoLevels {
    pub instrument_id: String,
    pub side: String,
    pub take_profit: String,
    pub stop_loss: String,
    /// Whether the ticket may refill them as the entry moves: the rule-based
    /// levels, yes; the analyst's, which the operator chose, no.
    pub refill: bool,
}

impl AutoLevels {
    /// What `d` carries, as the ticket's own to refill.
    pub fn of(d: &OrderDraft) -> AutoLevels {
        AutoLevels {
            instrument_id: d.instrument_id.clone(),
            side: d.side.clone(),
            take_profit: d.take_profit_price.trim().to_string(),
            stop_loss: d.stop_loss_price.trim().to_string(),
            refill: true,
        }
    }

    /// What `d` carries, kept as chosen: never refilled, but still taken
    /// off when the instrument or side changes ([`left_behind`]).
    pub fn kept(d: &OrderDraft) -> AutoLevels {
        AutoLevels {
            refill: false,
            ..AutoLevels::of(d)
        }
    }
}

/// Whether the take-profit and stop-loss on the ticket are the ticket's to
/// fill: both empty, or exactly what it filled last (`last_auto`). Anything
/// the operator typed is theirs, and an automatic suggestion never overwrites
/// it; "Use these levels" still can, on their click.
pub fn auto_owned(d: &OrderDraft, last_auto: Option<&AutoLevels>) -> bool {
    let (tp, sl) = (d.take_profit_price.trim(), d.stop_loss_price.trim());
    (tp.is_empty() && sl.is_empty())
        || last_auto.is_some_and(|a| a.refill && a.take_profit == tp && a.stop_loss == sl)
}

/// The draft with the levels the ticket filled in taken off again, once the
/// instrument or side they were for has changed: another stock's levels, or
/// a buy's on a sell, must not wait on the ticket for a suggestion that may
/// not come. `None` when there is nothing to take off: no levels of the
/// ticket's own, still the same instrument and side, or levels the operator
/// has since typed over (theirs to keep).
pub fn left_behind(d: &OrderDraft, last_auto: Option<&AutoLevels>) -> Option<OrderDraft> {
    let a = last_auto?;
    if a.instrument_id == d.instrument_id && a.side == d.side {
        return None;
    }
    if a.take_profit != d.take_profit_price.trim() || a.stop_loss != d.stop_loss_price.trim() {
        return None;
    }
    let mut out = d.clone();
    out.take_profit_price.clear();
    out.stop_loss_price.clear();
    Some(out)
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

/// The lines the panel shows for an answer with levels. `from_quote`: the
/// entry was the market order's touch, not a price on the ticket.
pub fn summary(v: &LevelsView, from_quote: bool) -> Vec<String> {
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
    let entry = if !from_quote {
        format!("your {} entry", v.entry)
    } else if v.side == "sell" {
        format!("the {} bid a market sell fills at", v.entry)
    } else {
        format!("the {} ask a market buy fills at", v.entry)
    };
    lines.push(format!(
        "Stop {}× ATR {side_word} {entry}; target {}× the risk.",
        v.atr_mult, v.reward_mult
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
            ask_from(&d, &c, None),
            Ok(LevelsAsk {
                instrument_id: "AAPL.US".into(),
                side: "buy".into(),
                entry: "338.2".parse().unwrap(),
                from_quote: false,
            })
        );
        let mut stop = d.clone();
        stop.order_type = "stop".into();
        stop.stop_price = "340".into();
        assert_eq!(ask_from(&stop, &c, None).unwrap().entry, Decimal::from(340));
        // A stop-limit asks from the end of its fill range nearest the stop.
        let mut buy_sl = d.clone();
        buy_sl.order_type = "stop_limit".into();
        buy_sl.stop_price = "100".into();
        buy_sl.limit_price = "101".into();
        assert_eq!(
            ask_from(&buy_sl, &c, None).unwrap().entry,
            Decimal::from(100)
        );
        let mut sell_sl = buy_sl.clone();
        sell_sl.side = "sell".into();
        sell_sl.limit_price = "99".into();
        assert_eq!(
            ask_from(&sell_sl, &c, None).unwrap().entry,
            Decimal::from(100)
        );
        let mut half = buy_sl.clone();
        half.limit_price = String::new();
        assert_eq!(ask_from(&half, &c, None), Err(NoAsk::NoEntry));
        // Either end moving makes an earlier answer stale.
        let asked = ask_from(&buy_sl, &c, None).unwrap();
        let mut moved_limit = buy_sl.clone();
        moved_limit.limit_price = "100.50".into();
        assert!(still_applies(&moved_limit, &c, &asked));
        moved_limit.limit_price = "99.50".into();
        assert!(!still_applies(&moved_limit, &c, &asked));
        // A market order with no quote yet: nothing is invented.
        let mut market = d.clone();
        market.order_type = "market".into();
        assert_eq!(ask_from(&market, &c, None), Err(NoAsk::NoQuote));
        let mut plain = d.clone();
        plain.bracket = false;
        assert_eq!(ask_from(&plain, &c, None), Err(NoAsk::NotBracket));
        for bad in ["338.205", "0", "-1", "abc"] {
            assert_eq!(
                ask_from(&bracket_limit("AAPL.US", "buy", bad), &c, None),
                Err(NoAsk::BadEntry),
                "{bad}"
            );
        }
        assert_eq!(
            ask_from(&bracket_limit("BTC-USD.X", "buy", "60000"), &c, None),
            Err(NoAsk::NotAnEquity)
        );
        assert_eq!(
            ask_from(&bracket_limit("AAP", "buy", "10"), &c, None),
            Err(NoAsk::Unresolved)
        );
        // A stock outside the registry is asked for under its SYM.US id.
        assert_eq!(
            ask_from(&bracket_limit("F.US", "sell", "12.34"), &c, None)
                .unwrap()
                .instrument_id,
            "F.US"
        );
    }

    #[test]
    fn using_a_suggestion_changes_only_take_profit_and_stop_loss() {
        let c = instrument_choices();
        let d = bracket_limit("AAPL.US", "buy", "338.20");
        let asked = ask_from(&d, &c, None).unwrap();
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
        let asked = ask_from(&d, &c, None).unwrap();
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
        let asked = ask_from(&d, &c, None).unwrap();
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
        let lines = summary(&v, false);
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
        assert!(summary(&v, false)[0].contains("account-default-feed (SIP refused)"));
    }

    fn quote(id: &str, bid: Option<&str>, ask: Option<&str>) -> MarketQuoteView {
        MarketQuoteView {
            instrument_id: id.into(),
            bid: bid.map(str::to_string),
            ask: ask.map(str::to_string),
            ..MarketQuoteView::default()
        }
    }

    fn bracket_market(id: &str, side: &str) -> OrderDraft {
        let mut d = bracket_limit(id, side, "");
        d.order_type = "market".into();
        d
    }

    /// A market order names no price: its levels are measured from the touch
    /// it would fill against, the ask for a buy and the bid for a sell, and
    /// only from a usable quote for the same instrument.
    #[test]
    fn a_market_order_is_measured_from_its_side_of_the_quote() {
        let c = instrument_choices();
        let q = quote("AAPL.US", Some("338.10"), Some("338.20"));
        let buy = ask_from(&bracket_market("AAPL.US", "buy"), &c, Some(&q)).unwrap();
        assert_eq!(
            buy,
            LevelsAsk {
                instrument_id: "AAPL.US".into(),
                side: "buy".into(),
                entry: "338.2".parse().unwrap(),
                from_quote: true,
            }
        );
        let sell = ask_from(&bracket_market("AAPL.US", "sell"), &c, Some(&q)).unwrap();
        assert_eq!(sell.entry, "338.1".parse::<Decimal>().unwrap());
        // Another instrument's quote, a missing side, a zero and an off-grid
        // price are no reference at all.
        for bad in [
            quote("SPY.US", Some("1"), Some("2")),
            quote("AAPL.US", Some("338.10"), None),
            quote("AAPL.US", Some("338.10"), Some("0")),
            quote("AAPL.US", Some("338.10"), Some("338.205")),
        ] {
            assert_eq!(
                ask_from(&bracket_market("AAPL.US", "buy"), &c, Some(&bad)),
                Err(NoAsk::NoQuote),
                "{bad:?}"
            );
        }
        // A limit order still asks from its own price, whatever the quote.
        let limit = bracket_limit("AAPL.US", "buy", "330");
        assert_eq!(
            ask_from(&limit, &c, Some(&q)).unwrap().entry,
            Decimal::from(330)
        );
        assert!(!ask_from(&limit, &c, Some(&q)).unwrap().from_quote);
    }

    /// An answer measured from the quote fits while the ticket is still a
    /// market bracket on the same instrument and side, wherever the quote
    /// went since; the ticket stands on it rather than asking on every quote.
    #[test]
    fn a_quote_measured_answer_outlives_the_quote_but_not_the_order() {
        let c = instrument_choices();
        let d = bracket_market("AAPL.US", "buy");
        let asked = ask_from(&d, &c, Some(&quote("AAPL.US", None, Some("338.20")))).unwrap();
        assert!(still_applies(&d, &c, &asked));
        let later = quote("AAPL.US", None, Some("339.00"));
        assert_eq!(
            current_ask(&d, &c, Some(&later), Some(&asked)),
            Ok(asked.clone())
        );
        // Use it: the levels land on the market order.
        let out = apply(&d, &c, &asked, &view("334.07", "346.46")).unwrap();
        assert_eq!(
            (out.take_profit_price.as_str(), out.stop_loss_price.as_str()),
            ("346.46", "334.07")
        );
        // The side, the instrument, the order type or the bracket changing
        // ends it, and the ticket asks afresh.
        let mut sell = d.clone();
        sell.side = "sell".into();
        let mut spy = d.clone();
        spy.instrument_id = "SPY.US".into();
        let mut limit = d.clone();
        limit.order_type = "limit".into();
        limit.limit_price = "338.20".into();
        let mut plain = d.clone();
        plain.bracket = false;
        for moved in [&sell, &spy, &limit, &plain] {
            assert!(!still_applies(moved, &c, &asked), "{moved:?}");
            assert_eq!(apply(moved, &c, &asked, &view("334.07", "346.46")), None);
        }
        assert_eq!(
            current_ask(&limit, &c, Some(&later), Some(&asked)).unwrap(),
            LevelsAsk {
                instrument_id: "AAPL.US".into(),
                side: "buy".into(),
                entry: "338.2".parse().unwrap(),
                from_quote: false,
            }
        );
        // With nothing asked yet, the current quote is the reference.
        assert_eq!(
            current_ask(&d, &c, Some(&later), None).unwrap().entry,
            "339".parse::<Decimal>().unwrap()
        );
    }

    /// The ticket fills empty levels, and refills only what it filled itself;
    /// anything typed is the operator's.
    #[test]
    fn automatic_levels_never_overwrite_what_the_operator_typed() {
        let mut d = bracket_limit("AAPL.US", "buy", "338.20");
        assert!(auto_owned(&d, None));
        d.take_profit_price = " 346.46 ".into();
        d.stop_loss_price = "334.07".into();
        let filled = AutoLevels::of(&d);
        assert_eq!(filled.take_profit, "346.46");
        assert!(auto_owned(&d, Some(&filled)));
        assert!(!auto_owned(&d, None));
        d.stop_loss_price = "335".into();
        assert!(!auto_owned(&d, Some(&filled)));
        // Levels kept as chosen (the analyst's) are not refilled.
        assert!(!auto_owned(&d, Some(&AutoLevels::kept(&d))));
        // One of the two typed and the other empty is the operator's too.
        let mut half = bracket_limit("AAPL.US", "buy", "338.20");
        half.take_profit_price = "350".into();
        assert!(!auto_owned(&half, None));
    }

    #[test]
    fn a_market_answer_says_which_touch_it_was_measured_from() {
        let v = view("334.07", "346.46");
        assert_eq!(
            summary(&v, true)[1],
            "Stop 1× ATR below the 338.2 ask a market buy fills at; target 2× the risk."
        );
        let mut s = v.clone();
        s.side = "sell".into();
        assert!(summary(&s, true)[1].contains("above the 338.2 bid a market sell fills at"));
    }

    /// Levels the ticket filled for one instrument and side come off when
    /// either changes; the operator's own stay.
    #[test]
    fn filled_levels_come_off_when_the_instrument_or_side_changes() {
        let mut d = bracket_market("AAPL.US", "buy");
        d.take_profit_price = "346.46".into();
        d.stop_loss_price = "334.07".into();
        let filled = AutoLevels::of(&d);
        assert_eq!(left_behind(&d, Some(&filled)), None, "still theirs to keep");
        assert_eq!(left_behind(&d, None), None);
        // The entry moving is not a change of instrument: the levels stay for
        // the refill.
        let mut limit = d.clone();
        limit.order_type = "limit".into();
        limit.limit_price = "330".into();
        assert_eq!(left_behind(&limit, Some(&filled)), None);
        for moved in [
            OrderDraft {
                instrument_id: "SPY.US".into(),
                ..d.clone()
            },
            OrderDraft {
                side: "sell".into(),
                ..d.clone()
            },
        ] {
            let out = left_behind(&moved, Some(&filled)).expect("taken off");
            assert!(out.take_profit_price.is_empty() && out.stop_loss_price.is_empty());
            assert_eq!(out.instrument_id, moved.instrument_id);
            assert_eq!(out.side, moved.side);
        }
        // Kept levels still come off with their instrument.
        let kept = AutoLevels::kept(&d);
        let mut spy = d.clone();
        spy.instrument_id = "SPY.US".into();
        assert!(left_behind(&spy, Some(&kept)).is_some());
        // Typed over since: the operator's, kept.
        let mut typed = d.clone();
        typed.instrument_id = "SPY.US".into();
        typed.stop_loss_price = "570".into();
        assert_eq!(left_behind(&typed, Some(&filled)), None);
    }
}
