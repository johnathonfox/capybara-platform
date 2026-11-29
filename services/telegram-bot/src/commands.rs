//! The command grammar, and symbol resolution on the web ticket's rules.
//! Parsing is the only thing that reads message text; everything else is a
//! typed command.

pub use cmd::Cmd;

/// `Cmd` lives in its own module so one lint allowance can cover the code
/// teloxide's `BotCommands` derive generates beside it. From Rust 1.100 that
/// generated code trips `unreachable_code` (an "unreachable call" at the
/// derive), which `-D warnings` turns into a build error; none of our own code
/// is involved, and the allowance reaches nothing else in this file.
mod cmd {
    #![allow(unreachable_code)]

    use teloxide::utils::command::BotCommands;

    #[derive(BotCommands, Clone, Debug, PartialEq)]
    #[command(
        rename_rule = "lowercase",
        description = "Read-only. This bot places no orders."
    )]
    pub enum Cmd {
        #[command(description = "mode, arming, risk checks, order path, what is firing")]
        Status,
        #[command(description = "broker positions with ledger and stop coverage")]
        Positions,
        #[command(description = "the newest orders")]
        Orders(String),
        #[command(description = "equity, cash, buying power")]
        Account,
        #[command(description = "ideas ready to act on")]
        Ideas,
        #[command(description = "today's LLM spend against the caps")]
        Budget,
        #[command(description = "the command list")]
        Help,
        #[command(description = "the command list")]
        Start,
    }
}

/// `/orders 25` -> 25; anything else, or nothing, is the default. Capped at
/// what core-api serves (500) and never zero.
pub fn orders_limit(arg: &str) -> u32 {
    arg.trim()
        .parse::<u32>()
        .ok()
        .filter(|n| *n > 0)
        .unwrap_or(10)
        .min(500)
}

/// How a typed symbol resolved. The rules are the web ticket's
/// (`services/web-ui/src/order/ticket.rs::resolve_typed`): a registry id in
/// any case; a crypto pair by its base, `BASE-QUOTE`, `BASE/QUOTE` or
/// `BASEQUOTE`; else a US stock as `SYM.US` (DECISIONS 20). `BTC` and `ETH`
/// match both a pair and a possible stock and are never auto-picked.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolved {
    Instrument(String),
    Ambiguous(Vec<String>),
    Unknown,
}

pub fn resolve_symbol(registry: &contracts::registry::Registry, typed: &str) -> Resolved {
    let t = typed.trim();
    if t.is_empty() {
        return Resolved::Unknown;
    }
    let upper = t.to_ascii_uppercase();
    let ids: Vec<&str> = registry.iter().map(|i| i.id.as_str()).collect();
    if let Some(id) = ids.iter().find(|id| id.eq_ignore_ascii_case(t)) {
        return Resolved::Instrument((*id).to_string());
    }
    // Crypto pairs: `BTC`, `BTC-USD`, `BTC/USD`, `BTCUSD` all name BTC-USD.X.
    let pair_hits: Vec<String> = ids
        .iter()
        .filter(|id| id.ends_with(".X"))
        .filter(|id| {
            let body = &id[..id.len() - 2]; // BTC-USD
            let (base, quote) = body.split_once('-').unwrap_or((body, ""));
            upper == base
                || upper == body
                || upper == format!("{base}/{quote}")
                || upper == format!("{base}{quote}")
        })
        .map(|id| id.to_string())
        .collect();
    // A US stock: the equity grammar, with or without `.US`.
    let stock = {
        let sym = contracts::registry::equity_symbol_of_id(&upper)
            .map(str::to_string)
            .unwrap_or_else(|| upper.clone());
        if contracts::registry::is_equity_symbol(&sym) {
            contracts::registry::synthetic_equity_id(&sym)
                .filter(|id| registry.instrument(id).is_some())
        } else {
            None
        }
    };
    let explicit_stock = upper.ends_with(".US");
    match (pair_hits.len(), stock) {
        (0, Some(id)) => Resolved::Instrument(id),
        (1, None) => Resolved::Instrument(pair_hits[0].clone()),
        (1, Some(id)) if explicit_stock => Resolved::Instrument(id),
        (0, None) => Resolved::Unknown,
        (_, stock) => {
            let mut all = pair_hits;
            if let Some(id) = stock {
                all.push(id);
            }
            Resolved::Ambiguous(all)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use teloxide::utils::command::BotCommands;

    #[test]
    fn the_orders_argument_is_a_bounded_count_with_a_default() {
        assert_eq!(orders_limit(""), 10);
        assert_eq!(orders_limit(" 25 "), 25);
        assert_eq!(orders_limit("0"), 10);
        assert_eq!(orders_limit("9999"), 500);
        assert_eq!(orders_limit("ten"), 10);
    }

    #[test]
    fn commands_parse_in_lowercase_with_an_optional_argument() {
        let me = "capybot";
        assert_eq!(Cmd::parse("/status", me).unwrap(), Cmd::Status);
        assert_eq!(
            Cmd::parse("/orders 5", me).unwrap(),
            Cmd::Orders("5".into())
        );
        assert_eq!(
            Cmd::parse("/orders", me).unwrap(),
            Cmd::Orders(String::new())
        );
        assert!(
            Cmd::parse("/buy AAPL 10", me).is_err(),
            "no actions in this slice"
        );
    }

    #[test]
    fn symbols_resolve_on_the_ticket_rules() {
        let r = contracts::registry::Registry::load_default().unwrap();
        assert_eq!(
            resolve_symbol(&r, "aapl"),
            Resolved::Instrument("AAPL.US".into())
        );
        assert_eq!(
            resolve_symbol(&r, "AAPL.US"),
            Resolved::Instrument("AAPL.US".into())
        );
        assert_eq!(
            resolve_symbol(&r, "nvda"),
            Resolved::Instrument("NVDA.US".into()),
            "a synthetic US stock"
        );
        assert_eq!(
            resolve_symbol(&r, "btc/usd"),
            Resolved::Instrument("BTC-USD.X".into())
        );
        assert_eq!(
            resolve_symbol(&r, "BTCUSD"),
            Resolved::Instrument("BTC-USD.X".into())
        );
        assert_eq!(
            resolve_symbol(&r, "btc-usd.x"),
            Resolved::Instrument("BTC-USD.X".into())
        );
        // BTC is a pair and a possible stock: never auto-picked.
        assert!(
            matches!(resolve_symbol(&r, "btc"), Resolved::Ambiguous(v) if v.contains(&"BTC-USD.X".to_string()))
        );
        assert_eq!(
            resolve_symbol(&r, "BTC.US"),
            Resolved::Instrument("BTC.US".into()),
            "the suffix chooses the stock"
        );
        assert_eq!(resolve_symbol(&r, ""), Resolved::Unknown);
        assert_eq!(resolve_symbol(&r, "not a symbol!"), Resolved::Unknown);
    }
}
