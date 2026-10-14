//! Whether the broker will short an equity a brief asks to short (BACKLOG
//! `SB-2`).
//!
//! An operator can untick Long only on an equity the broker marks
//! `shortable: false` (SOXL today). The agents would then author a short
//! spec, core-api's gate could approve it, and the pre-trade gate would
//! refuse every live short entry. `create` asks the broker once and makes
//! such a brief long-only, with reason `not_shortable`, before anything is
//! spent on it.
use std::collections::HashMap;
use std::sync::Arc;

use contracts::brief_ops::long_only_reason;

use crate::risk::asset::AssetCache;
use crate::submit::alpaca::TradingClient;

/// Where `create` learns an equity's shortable flag.
#[derive(Clone)]
pub enum Shortability {
    /// No broker client here (submission disarmed): not checked. The
    /// operator's side rule stands, and the pre-trade gate still refuses a
    /// short on an asset the broker will not short.
    Unchecked,
    /// The order path's paced client, behind a short cache of its own.
    Broker {
        client: Arc<TradingClient>,
        cache: Arc<AssetCache>,
    },
    /// Fixed answers by Alpaca symbol (tests).
    Fixed(Arc<HashMap<String, bool>>),
}

impl Shortability {
    /// `Some(false)`: the broker will not short `alpaca_symbol`. `None`: not
    /// known (unchecked, a failed read, not listed, or no flag in the answer).
    pub async fn shortable(&self, alpaca_symbol: &str) -> Option<bool> {
        match self {
            Shortability::Unchecked => None,
            Shortability::Broker { client, cache } => cache
                .get_or_fetch(alpaca_symbol, || client.fetch_asset(alpaca_symbol))
                .await
                .and_then(|facts| facts.shortable),
            Shortability::Fixed(answers) => answers.get(alpaca_symbol).copied(),
        }
    }
}

/// The side rule a brief keeps once the broker has answered: a brief that
/// asks for shorts on an equity the broker will not short becomes long-only,
/// reason `not_shortable`. An unknown answer changes nothing.
pub fn side_rule(
    long_only: bool,
    reason: &'static str,
    shortable: Option<bool>,
) -> (bool, &'static str) {
    if !long_only && shortable == Some(false) {
        (true, long_only_reason::NOT_SHORTABLE)
    } else {
        (long_only, reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shorts_on_an_unshortable_equity_become_long_only() {
        assert_eq!(
            side_rule(false, long_only_reason::OPERATOR, Some(false)),
            (true, long_only_reason::NOT_SHORTABLE)
        );
    }

    #[test]
    fn a_shortable_or_unknown_equity_keeps_the_operators_choice() {
        for shortable in [Some(true), None] {
            assert_eq!(
                side_rule(false, long_only_reason::OPERATOR, shortable),
                (false, long_only_reason::OPERATOR)
            );
        }
    }

    #[test]
    fn a_long_only_brief_is_never_touched() {
        for (reason, shortable) in [
            (long_only_reason::OPERATOR, Some(false)),
            (long_only_reason::CRYPTO, None),
        ] {
            assert_eq!(side_rule(true, reason, shortable), (true, reason));
        }
    }

    #[tokio::test]
    async fn fixed_answers_and_unchecked_read_as_given() {
        let fixed = Shortability::Fixed(Arc::new(HashMap::from([("SOXL".to_string(), false)])));
        assert_eq!(fixed.shortable("SOXL").await, Some(false));
        assert_eq!(fixed.shortable("AAPL").await, None);
        assert_eq!(Shortability::Unchecked.shortable("SOXL").await, None);
    }
}
