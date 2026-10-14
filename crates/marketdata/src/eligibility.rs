//! Which minute-bar fields a stock print may update, from its sale conditions
//! and tape (BACKLOG `F-25`).
//!
//! The rules are Alpaca's own, "How are bars aggregated?" in its market-data
//! FAQ (docs.alpaca.markets/us/docs/market-data-faq, read 2026-10-14), which in
//! turn follows the CTS (tapes A/B) and UTP (tape C) specifications. They are
//! applied so a live-built SIP bar is the bar Alpaca's REST history returns
//! for the same minute: the backtest gate reads REST bars and a live bot reads
//! live ones, so the two must agree (principle 8's determinism, one level
//! down).
//!
//! Only the MINUTE column is modelled. For minute bars Alpaca's open/close
//! and high/low columns are identical for every condition, and its "first
//! trade of the bar only" rule applies to daily bars alone, so a print either
//! moves the bar's prices or it does not.
//!
//! A print with several conditions takes the strictest rule. A condition the
//! table does not list restricts nothing, as in Alpaca's own aggregation.

/// What one print may update on a minute bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BarEligibility {
    /// Open, high, low and close.
    pub price: bool,
    /// Volume and trade count.
    pub volume: bool,
}

impl BarEligibility {
    /// A print with no restricting condition: a regular sale, or any crypto
    /// print (crypto trades carry no conditions).
    pub const ALL: Self = Self {
        price: true,
        volume: true,
    };
    const VOLUME_ONLY: Self = Self {
        price: false,
        volume: true,
    };
    const NOTHING: Self = Self {
        price: false,
        volume: false,
    };

    fn and(self, other: Self) -> Self {
        Self {
            price: self.price && other.price,
            volume: self.volume && other.volume,
        }
    }
}

/// The minute-bar rule for one condition code on `tape`.
///
/// Only `B` depends on the tape: on the NYSE tapes (A, B) it is an average
/// price trade, on Nasdaq's (C) a bunched trade. A `B` on any other or a
/// missing tape takes the stricter reading.
fn rule(condition: &str, tape: &str) -> BarEligibility {
    match condition {
        // Average price (A/B) or bunched (C).
        "B" => {
            if tape == "C" {
                BarEligibility::ALL
            } else {
                BarEligibility::VOLUME_ONLY
            }
        }
        // Cash sale, bunched sold, price variation, odd lot, next day, prior
        // reference price, seller, extended trading hours (sold out of
        // sequence), contingent, average price (C/O), sold out of sequence,
        // derivatively priced, qualified contingent.
        "C" | "G" | "H" | "I" | "N" | "P" | "R" | "U" | "V" | "W" | "Z" | "4" | "7" => {
            BarEligibility::VOLUME_ONLY
        }
        // Market center official close and open; corrected consolidated close.
        "M" | "Q" | "9" => BarEligibility::NOTHING,
        // Regular sale (" " on A/B, "@" on C/O), acquisition, distribution,
        // automatic execution, intermarket sweep, rule 127/155, sold last,
        // opening trade, extended hours trade, cross, yellow flag, reopening
        // and closing trades, and anything the table does not list.
        _ => BarEligibility::ALL,
    }
}

/// What a print with `conditions` on `tape` may update on a minute bar: the
/// strictest of its conditions' rules.
pub fn minute_bar(conditions: &[String], tape: &str) -> BarEligibility {
    conditions
        .iter()
        .fold(BarEligibility::ALL, |acc, c| acc.and(rule(c.trim(), tape)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn conds(cs: &[&str]) -> Vec<String> {
        cs.iter().map(|c| c.to_string()).collect()
    }

    /// Every row of Alpaca's table, minute column, on each tape it lists.
    #[test]
    fn each_condition_follows_alpacas_minute_column() {
        let all = BarEligibility::ALL;
        let vol = BarEligibility::VOLUME_ONLY;
        let none = BarEligibility::NOTHING;
        let table: &[(&str, &str, BarEligibility)] = &[
            (" ", "A", all),
            ("", "B", all),
            ("@", "C", all),
            ("A", "C", all),
            ("B", "A", vol),
            ("B", "B", vol),
            ("B", "C", all),
            ("C", "A", vol),
            ("C", "C", vol),
            ("D", "C", all),
            ("E", "A", all),
            ("F", "A", all),
            ("F", "C", all),
            ("G", "C", vol),
            ("H", "B", vol),
            ("I", "A", vol),
            ("I", "C", vol),
            ("K", "A", all),
            ("L", "C", all),
            ("M", "A", none),
            ("M", "C", none),
            ("N", "C", vol),
            ("O", "A", all),
            ("O", "C", all),
            ("P", "A", vol),
            ("Q", "C", none),
            ("R", "C", vol),
            ("T", "A", all),
            ("T", "C", all),
            ("U", "C", vol),
            ("V", "A", vol),
            ("W", "C", vol),
            ("X", "B", all),
            ("Y", "C", all),
            ("Z", "A", vol),
            ("4", "C", vol),
            ("5", "A", all),
            ("6", "C", all),
            ("7", "A", vol),
            ("9", "C", none),
        ];
        for (code, tape, want) in table {
            assert_eq!(
                minute_bar(&conds(&[code]), tape),
                *want,
                "{code:?} on {tape}"
            );
        }
    }

    /// Alpaca's own worked example, on a minute bar: `@ 4 I` moves volume
    /// only, and so does `@ 4` (derivatively priced is red for minutes).
    #[test]
    fn the_strictest_condition_wins() {
        let vol = BarEligibility::VOLUME_ONLY;
        assert_eq!(minute_bar(&conds(&["@", "4", "I"]), "C"), vol);
        assert_eq!(minute_bar(&conds(&["@", "4"]), "C"), vol);
        assert_eq!(minute_bar(&conds(&["@"]), "C"), BarEligibility::ALL);
        assert_eq!(
            minute_bar(&conds(&["@", "I", "M"]), "C"),
            BarEligibility::NOTHING
        );
        // Extended hours plus odd lot: a pre-market odd lot moves no price.
        assert_eq!(minute_bar(&conds(&["@", "T", "I"]), "C"), vol);
    }

    #[test]
    fn no_conditions_and_unlisted_ones_restrict_nothing() {
        assert_eq!(minute_bar(&[], ""), BarEligibility::ALL);
        assert_eq!(minute_bar(&conds(&["S"]), "A"), BarEligibility::ALL);
    }

    /// A `B` whose tape is missing takes the stricter (NYSE) reading.
    #[test]
    fn a_b_without_a_tape_is_read_strictly() {
        assert_eq!(minute_bar(&conds(&["B"]), ""), BarEligibility::VOLUME_ONLY);
    }

    proptest! {
        /// Adding a condition never widens what a print may update, and the
        /// order of conditions never matters.
        #[test]
        fn more_conditions_never_widen(
            cs in proptest::collection::vec(
                prop::sample::select(vec![" ", "@", "B", "C", "F", "I", "M", "T", "Z", "4", "9", "X"]),
                0..5,
            ),
            extra in prop::sample::select(vec![" ", "@", "B", "I", "M", "Q", "T", "7"]),
            tape in prop::sample::select(vec!["A", "B", "C", ""]),
        ) {
            let base = minute_bar(&conds(&cs), tape);
            let mut more = cs.clone();
            more.push(extra);
            let wider = minute_bar(&conds(&more), tape);
            prop_assert!(!wider.price || base.price);
            prop_assert!(!wider.volume || base.volume);
            let mut rev = cs.clone();
            rev.reverse();
            prop_assert_eq!(minute_bar(&conds(&rev), tape), base);
        }
    }
}
