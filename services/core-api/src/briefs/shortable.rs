//! Whether the broker will short an equity a brief asks to short (BACKLOG
//! `SB-2`).
//!
//! An operator can untick Long only on an equity the broker marks
//! `shortable: false` (SOXL today). The agents would then author a short
//! spec, core-api's gate could approve it, and the pre-trade gate would
//! refuse every live short entry. `create` asks the broker once and makes
//! such a brief long-only, with reason `not_shortable`, before anything is
//! spent on it.
use contracts::brief_ops::long_only_reason;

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
        use crate::risk::asset::{AssetFacts, AssetLookup, Listing};
        use std::collections::HashMap;
        use std::sync::Arc;
        let soxl = AssetFacts {
            listing: Listing::Tradable,
            shortable: Some(false),
        };
        let fixed = AssetLookup::Fixed(Arc::new(HashMap::from([("SOXL".to_string(), soxl)])));
        assert_eq!(fixed.shortable("SOXL").await, Some(false));
        assert_eq!(fixed.shortable("AAPL").await, None);
        assert_eq!(AssetLookup::Unchecked.shortable("SOXL").await, None);
    }
}
