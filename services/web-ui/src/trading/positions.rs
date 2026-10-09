//! Pure positions-panel merge over the three numbers that all claim to be
//! "the position" (spec finding I3):
//!
//! 1. **The Postgres ledger** (`GET /positions/ledger`) — `Σ filled buys −
//!    Σ filled sells` over `oms_orders`. **This is the number
//!    `POST /positions/{id}/close` actually acts on**
//!    (`core-api/src/submit/http.rs::close_position` reads
//!    `db::net_position`), so it is the required field on every row.
//! 2. **Broker truth** (`GET /positions`) — a live Alpaca read.
//! 3. **The gateway's Redis running net** (websocket `position.update`) —
//!    accumulated only from the events that gateway process has personally
//!    observed, with no TTL and no reconciliation.
//!
//! Where they disagree the panel **shows all of them and says so** rather
//! than silently picking one. Nothing in Branch 2 renders a Close button
//! (that is Branch 4), but the row is built so the number beside it, when it
//! arrives, is already the one the server will use.
//!
//! **Every zero and equality decision compares as `Decimal`, never as a
//! string.** The legacy React panel filtered with `net_qty !== "0"`, so a
//! flat `"0.00"` rendered as an open position. Display is still the verbatim
//! decimal string — parsing happens only to compare (CLAUDE.md principle #4).

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use contracts::ws::PositionUpdate;
use rust_decimal::Decimal;

use crate::api::{LedgerPositionView, PositionView};

/// One positions-panel row. Derives `PartialEq` so a `use_memo` over a
/// `Vec<PositionRow>` suppresses re-renders when a quote tick leaves the
/// positions unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PositionRow {
    pub instrument_id: String,
    /// The Postgres ledger net — **the number a Close will act on**. `"0"`
    /// when the ledger has no row for this instrument, which is itself worth
    /// showing beside a non-zero broker qty.
    pub ledger_qty: String,
    /// Broker truth, when the broker reports this instrument at all.
    pub broker_qty: Option<String>,
    /// The gateway's running net, when the socket has one.
    pub live_qty: Option<String>,
    /// Broker average entry price. Broker-only; the ledger does not carry it.
    pub avg_price: Option<String>,
    /// The broker's market value, cost basis, unrealized P&L (and as a
    /// fraction of cost) and last price (gap #25). Broker-only, verbatim;
    /// `None` when the broker does not hold the instrument or omitted the
    /// figure.
    pub market_value: Option<String>,
    pub cost_basis: Option<String>,
    pub unrealized_pl: Option<String>,
    pub unrealized_plpc: Option<String>,
    pub current_price: Option<String>,
    /// True when the ledger and broker figures differ as `Decimal`s, when the
    /// broker reports a position the ledger does not, or when either value
    /// could not be parsed at all. All three are things an operator must see,
    /// not things to resolve silently.
    pub broker_disagrees: bool,
    /// True when the ledger and the gateway's live running net differ as
    /// `Decimal`s, or the live value could not be parsed. Distinct from
    /// `broker_disagrees` — a different disagreement, needing its own flag,
    /// not an overload of the existing one. Unlike the broker, the gateway's
    /// live net is best-effort with "no TTL and no reconciliation" (see
    /// module doc), so an *absent* live report is not itself a disagreement
    /// and does not set this flag — only a live report that actually
    /// conflicts with the ledger does. This is what catches the case
    /// `broker_disagrees` cannot: a live-only instrument, where `broker_qty`
    /// is also absent and `broker_disagrees` stays silent.
    pub live_disagrees: bool,
}

/// Parse a wire quantity. `None` for anything that is not a decimal — the
/// caller treats that as "unknown", never as zero.
fn qty(raw: &str) -> Option<Decimal> {
    Decimal::from_str(raw.trim()).ok()
}

/// True when the value is a decimal that is exactly zero. An unparseable
/// value is **not** zero: it is unknown, and an unknown position stays on
/// screen.
fn is_flat(raw: &str) -> bool {
    qty(raw) == Some(Decimal::ZERO)
}

/// Build one row per instrument across all three sources.
///
/// A row is kept when **any** source reports a non-zero (or unparseable)
/// quantity. Rows are sorted by `instrument_id`, so the order is total and a
/// re-render never reshuffles them.
pub fn merge_positions(
    ledger: &[LedgerPositionView],
    broker: &[PositionView],
    live: &BTreeMap<String, PositionUpdate>,
) -> Vec<PositionRow> {
    let by_ledger: BTreeMap<&str, &LedgerPositionView> = ledger
        .iter()
        .map(|l| (l.instrument_id.as_str(), l))
        .collect();
    let by_broker: BTreeMap<&str, &PositionView> = broker
        .iter()
        .map(|b| (b.instrument_id.as_str(), b))
        .collect();

    let ids: BTreeSet<&str> = by_ledger
        .keys()
        .copied()
        .chain(by_broker.keys().copied())
        .chain(live.keys().map(|k| k.as_str()))
        .collect();

    ids.into_iter()
        .filter_map(|id| {
            let ledger_qty = by_ledger
                .get(id)
                .map(|l| l.net_qty.clone())
                .unwrap_or_else(|| "0".to_string());
            let broker_qty = by_broker.get(id).map(|b| b.qty.clone());
            let live_qty = live.get(id).map(|p| p.net_qty.clone());
            let avg_price = by_broker.get(id).map(|b| b.avg_price.clone());
            let broker_field = |f: fn(&PositionView) -> &Option<String>| {
                by_broker.get(id).and_then(|b| f(b).clone())
            };

            // Decimal comparison, never string comparison: "0.00" is flat.
            let all_flat = is_flat(&ledger_qty)
                && broker_qty.as_deref().map(is_flat).unwrap_or(true)
                && live_qty.as_deref().map(is_flat).unwrap_or(true);
            if all_flat {
                return None;
            }

            let broker_disagrees = match (&broker_qty, qty(&ledger_qty)) {
                // Broker has no row: a disagreement only if the ledger claims
                // a position the broker does not report.
                (None, Some(l)) => l != Decimal::ZERO,
                (None, None) => true, // ledger qty unreadable
                (Some(b), Some(l)) => match qty(b) {
                    Some(b) => b != l,
                    None => true, // broker qty unreadable
                },
                (Some(_), None) => true, // ledger qty unreadable
            };

            // Ledger vs. live: unlike the broker comparison above, an absent
            // live value is not a disagreement — the gateway's running net
            // has no TTL and no reconciliation, so simply never having seen
            // this instrument is the normal case, not a discrepancy.
            let live_disagrees = match (&live_qty, qty(&ledger_qty)) {
                (None, _) => false,
                (Some(v), Some(l)) => match qty(v) {
                    Some(v) => v != l,
                    None => true, // live qty unreadable
                },
                (Some(_), None) => true, // ledger qty unreadable
            };

            Some(PositionRow {
                instrument_id: id.to_string(),
                ledger_qty,
                broker_qty,
                live_qty,
                avg_price,
                market_value: broker_field(|b| &b.market_value),
                cost_basis: broker_field(|b| &b.cost_basis),
                unrealized_pl: broker_field(|b| &b.unrealized_pl),
                unrealized_plpc: broker_field(|b| &b.unrealized_plpc),
                current_price: broker_field(|b| &b.current_price),
                broker_disagrees,
                live_disagrees,
            })
        })
        .collect()
}

/// Whether the ledger read has answered, for the totals' disagreement count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerRead {
    Pending,
    Failed,
    Read,
}

/// The broker's account-wide exposure under the positions table (gap #25).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExposureTotals {
    /// Nothing to total: still loading, or the broker lists no position.
    Hidden,
    /// A total would be wrong or partial; the reason says why.
    Withheld(String),
    /// Sums of the broker's own figures over the positions it listed.
    Shown {
        /// Σ positive market values.
        long: Decimal,
        /// Σ negative market values (≤ 0).
        short: Decimal,
        net: Decimal,
        unrealized: Decimal,
        listed: usize,
        /// Rows where the ledger and the broker disagree on quantity, once
        /// the ledger has answered. `Err` carries why it has not: a count
        /// against a ledger nobody read would be invented.
        ledger_disagreements: Result<usize, LedgerRead>,
    },
}

/// Total the broker's figures, or say why not.
///
/// Withheld rather than partial when the broker could not be read, when it
/// left a position unvalued, or when a market value's sign disagrees with its
/// quantity's. That last check guards a short-position convention no captured
/// frame pins yet (PLAN, S15b): a short's market value is expected negative,
/// and a total built on the wrong sign would be off by twice the short.
///
/// Also withheld when the broker holds positions core-api could not list
/// (`unmapped`), or did not say whether it does: a total labelled
/// account-wide must not quietly leave a position out.
pub fn exposure_totals(
    broker: &[PositionView],
    broker_unavailable: bool,
    unmapped: Option<&[String]>,
    ledger: LedgerRead,
    rows: &[PositionRow],
) -> ExposureTotals {
    if broker_unavailable {
        return ExposureTotals::Withheld(
            "Totals not shown: the broker could not be read.".to_string(),
        );
    }
    match unmapped {
        None => {
            return ExposureTotals::Withheld(
                "Totals not shown: core-api did not say whether the broker holds positions it could not list."
                    .to_string(),
            )
        }
        Some(u) if !u.is_empty() => {
            return ExposureTotals::Withheld(format!(
                "Totals not shown: the broker holds {} position{} this platform cannot list ({}).",
                u.len(),
                if u.len() == 1 { "" } else { "s" },
                u.join(", ")
            ))
        }
        Some(_) => {}
    }
    if broker.is_empty() {
        return ExposureTotals::Hidden;
    }
    let (mut long, mut short, mut unrealized) = (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
    let mut unvalued = Vec::new();
    for b in broker {
        let mv = b.market_value.as_deref().and_then(qty);
        let upl = b.unrealized_pl.as_deref().and_then(qty);
        let (Some(mv), Some(upl), Some(q)) = (mv, upl, qty(&b.qty)) else {
            unvalued.push(b.instrument_id.as_str());
            continue;
        };
        if (q > Decimal::ZERO && mv < Decimal::ZERO) || (q < Decimal::ZERO && mv > Decimal::ZERO) {
            return ExposureTotals::Withheld(format!(
                "Totals not shown: the broker's market value for {} does not carry the sign of its quantity.",
                b.instrument_id
            ));
        }
        if mv >= Decimal::ZERO {
            long += mv;
        } else {
            short += mv;
        }
        unrealized += upl;
    }
    if !unvalued.is_empty() {
        return ExposureTotals::Withheld(format!(
            "Totals not shown: the broker did not value {}.",
            unvalued.join(", ")
        ));
    }
    ExposureTotals::Shown {
        long,
        short,
        net: long + short,
        unrealized,
        listed: broker.len(),
        ledger_disagreements: match ledger {
            LedgerRead::Read => Ok(rows.iter().filter(|r| r.broker_disagrees).count()),
            other => Err(other),
        },
    }
}

/// The line under the table, or none. `as_of_ns`: when the broker's figures
/// were read.
pub fn totals_note(t: &ExposureTotals, as_of_ns: Option<i64>) -> Option<String> {
    use crate::components::account_panel::{format_money_abs, format_signed_money};
    use crate::components::shell::format_balance;
    match t {
        ExposureTotals::Hidden => None,
        ExposureTotals::Withheld(why) => Some(why.clone()),
        ExposureTotals::Shown {
            long,
            short,
            net,
            unrealized,
            listed,
            ledger_disagreements,
        } => {
            let s = if *listed == 1 { "" } else { "s" };
            let when = as_of_ns
                .map(|t| format!(" (as of {})", crate::components::ui::format_et(t)))
                .unwrap_or_default();
            let mut line = format!(
                "Broker-reported, account-wide, over the {listed} position{s} listed{when}: long {} · short {} · net {} · unrealized {}.",
                format_money_abs(*long),
                format_balance(*short),
                format_balance(*net),
                format_signed_money(*unrealized),
            );
            match ledger_disagreements {
                Ok(0) | Err(LedgerRead::Pending) | Err(LedgerRead::Read) => {}
                Ok(n) => {
                    let s = if *n == 1 { "" } else { "s" };
                    line.push_str(&format!(
                        " The ledger disagrees with the broker on {n} instrument{s}; these are the broker's figures."
                    ));
                }
                Err(LedgerRead::Failed) => line.push_str(
                    " The ledger could not be read, so whether it agrees is not known; these are the broker's figures.",
                ),
            }
            Some(line)
        }
    }
}

/// The authoritative net quantity for one instrument in a freshly read ledger.
///
/// Used by `crate::screens::trading`'s confirm-time re-read, which asks
/// `GET /positions/ledger` for the current figure immediately before a close is
/// sent (see `crate::trading::action::still_matches_ledger`). Deliberately
/// **not** a lookup into the merged `PositionRow` set: that set is built from
/// the screen's one-shot seed fetch, which is precisely the frozen value the
/// live run caught.
///
/// **An absent instrument is flat, not unknown.** core-api excludes zero nets
/// from `GET /positions/ledger` (`submit/http.rs::ledger_positions`), so a
/// position someone else has just closed simply stops appearing — the same
/// convention [`merge_positions`] above applies when it defaults a missing
/// ledger row to `"0"`. Returning `"0"` is what makes a vanished position read
/// as a *change* to the staleness check, rather than as "no information",
/// which would wave a close through against a position that no longer exists.
pub fn ledger_net_qty(ledger: &[LedgerPositionView], instrument_id: &str) -> String {
    ledger
        .iter()
        .find(|l| l.instrument_id == instrument_id)
        .map(|l| l.net_qty.clone())
        .unwrap_or_else(|| "0".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(instrument_id: &str, net_qty: &str) -> LedgerPositionView {
        LedgerPositionView {
            instrument_id: instrument_id.into(),
            net_qty: net_qty.into(),
        }
    }

    fn broker(instrument_id: &str, qty: &str) -> PositionView {
        PositionView {
            instrument_id: instrument_id.into(),
            qty: qty.into(),
            avg_price: "100.00".into(),
            ..Default::default()
        }
    }

    fn valued(instrument_id: &str, qty: &str, mv: &str, upl: &str) -> PositionView {
        PositionView {
            market_value: Some(mv.into()),
            unrealized_pl: Some(upl.into()),
            ..broker(instrument_id, qty)
        }
    }

    // -- gap #25: the broker's valuation and the exposure totals ---------

    #[test]
    fn an_older_core_api_payload_decodes_with_no_valuation() {
        let v: PositionView =
            serde_json::from_str(r#"{"instrument_id":"AAPL.US","qty":"1","avg_price":"100"}"#)
                .unwrap();
        assert_eq!(v.market_value, None);
        assert_eq!(v.side, None);
    }

    #[test]
    fn rows_carry_the_brokers_valuation_and_a_ledger_only_row_has_none() {
        let rows = merge_positions(
            &[ledger("BTC-USD.X", "0.5"), ledger("ETH-USD.X", "1")],
            &[PositionView {
                cost_basis: Some("30000".into()),
                unrealized_plpc: Some("0.01".into()),
                current_price: Some("60600".into()),
                ..valued("BTC-USD.X", "0.5", "30300", "300")
            }],
            &BTreeMap::new(),
        );
        let btc = rows
            .iter()
            .find(|r| r.instrument_id == "BTC-USD.X")
            .unwrap();
        assert_eq!(btc.market_value.as_deref(), Some("30300"));
        assert_eq!(btc.unrealized_pl.as_deref(), Some("300"));
        assert_eq!(btc.cost_basis.as_deref(), Some("30000"));
        assert_eq!(btc.current_price.as_deref(), Some("60600"));
        let eth = rows
            .iter()
            .find(|r| r.instrument_id == "ETH-USD.X")
            .unwrap();
        assert_eq!(
            (eth.market_value.clone(), eth.unrealized_pl.clone()),
            (None, None)
        );
    }

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    #[test]
    fn totals_sum_long_and_short_apart_and_count_ledger_disagreements() {
        let broker = [
            valued("BTC-USD.X", "0.5", "30300", "300"),
            valued("AAPL.US", "-2", "-400.50", "-10.25"),
        ];
        let rows = merge_positions(&[ledger("BTC-USD.X", "0.4")], &broker, &BTreeMap::new());
        let t = exposure_totals(&broker, false, Some(&[]), LedgerRead::Read, &rows);
        assert_eq!(
            t,
            ExposureTotals::Shown {
                long: d("30300"),
                short: d("-400.50"),
                net: d("29899.50"),
                unrealized: d("289.75"),
                listed: 2,
                ledger_disagreements: Ok(2),
            }
        );
        let line = totals_note(&t, None).unwrap();
        assert!(line.starts_with("Broker-reported, account-wide, over the 2 positions listed: long $30,300.00 · short -$400.50 · net $29,899.50 · unrealized +$289.75."), "{line}");
        assert!(
            line.contains("The ledger disagrees with the broker on 2 instruments"),
            "{line}"
        );
    }

    fn totals(broker: &[PositionView]) -> ExposureTotals {
        exposure_totals(broker, false, Some(&[]), LedgerRead::Read, &[])
    }

    #[test]
    fn totals_are_withheld_rather_than_partial() {
        assert_eq!(
            totals_note(
                &exposure_totals(&[], true, Some(&[]), LedgerRead::Read, &[]),
                None
            )
            .as_deref(),
            Some("Totals not shown: the broker could not be read.")
        );
        assert_eq!(totals(&[]), ExposureTotals::Hidden);
        assert_eq!(totals_note(&ExposureTotals::Hidden, None), None);
        let unvalued = [valued("BTC-USD.X", "1", "10", "1"), broker("AAPL.US", "1")];
        assert_eq!(
            totals(&unvalued),
            ExposureTotals::Withheld("Totals not shown: the broker did not value AAPL.US.".into())
        );
        // A short whose market value came back positive: the convention no
        // captured frame pins yet. Withheld, not totalled on a guess.
        let flipped = [valued("AAPL.US", "-2", "400.50", "-10")];
        assert!(matches!(
            totals(&flipped),
            ExposureTotals::Withheld(w) if w.contains("does not carry the sign of its quantity")
        ));
    }

    /// The broker holds a position core-api could not list: an account-wide
    /// total over the rest would understate it, so none is shown. Nor when
    /// core-api did not say, even with no rows at all.
    #[test]
    fn totals_are_withheld_when_the_broker_holds_what_was_not_listed() {
        let listed = [valued("BTC-USD.X", "0.5", "30300", "300")];
        let skipped = vec!["SOLUSD".to_string()];
        assert_eq!(
            exposure_totals(&listed, false, Some(&skipped), LedgerRead::Read, &[]),
            ExposureTotals::Withheld(
                "Totals not shown: the broker holds 1 position this platform cannot list (SOLUSD)."
                    .into()
            )
        );
        assert!(matches!(
            exposure_totals(&[], false, Some(&skipped), LedgerRead::Read, &[]),
            ExposureTotals::Withheld(_)
        ));
        assert!(matches!(
            exposure_totals(&listed, false, None, LedgerRead::Read, &[]),
            ExposureTotals::Withheld(w) if w.contains("did not say")
        ));
        assert_eq!(crate::api::parse_unmapped_header(""), Vec::<String>::new());
        assert_eq!(
            crate::api::parse_unmapped_header("SOLUSD,DOGEUSD"),
            vec!["SOLUSD", "DOGEUSD"]
        );
    }

    /// A ledger nobody read is not a ledger that disagrees.
    #[test]
    fn the_disagreement_sentence_needs_a_ledger_that_answered() {
        let broker_rows = [valued("BTC-USD.X", "0.5", "30300", "300")];
        // A failed ledger read merges as empty: every row "disagrees".
        let rows = merge_positions(&[], &broker_rows, &BTreeMap::new());
        let failed = totals_note(
            &exposure_totals(&broker_rows, false, Some(&[]), LedgerRead::Failed, &rows),
            None,
        )
        .unwrap();
        assert!(!failed.contains("disagrees"), "{failed}");
        assert!(failed.contains("The ledger could not be read"), "{failed}");
        let pending = totals_note(
            &exposure_totals(&broker_rows, false, Some(&[]), LedgerRead::Pending, &rows),
            None,
        )
        .unwrap();
        assert!(!pending.contains("ledger"), "{pending}");
    }

    proptest::proptest! {
        /// Long and short are summed apart and add up to net exactly.
        #[test]
        fn long_plus_short_is_net(cents in proptest::collection::vec(-1_000_000i64..1_000_000, 1..8)) {
            let broker: Vec<PositionView> = cents
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let mv = Decimal::new(*c, 2);
                    let q = if *c < 0 { "-1" } else { "1" };
                    valued(&format!("X{i}.US"), q, &mv.to_string(), "0")
                })
                .collect();
            match exposure_totals(&broker, false, Some(&[]), LedgerRead::Read, &[]) {
                ExposureTotals::Shown { long, short, net, .. } => {
                    proptest::prop_assert_eq!(long + short, net);
                    proptest::prop_assert!(long >= Decimal::ZERO && short <= Decimal::ZERO);
                    proptest::prop_assert_eq!(net, cents.iter().map(|c| Decimal::new(*c, 2)).sum::<Decimal>());
                }
                other => proptest::prop_assert!(false, "{other:?}"),
            }
        }
    }

    fn live_map(updates: Vec<(&str, &str)>) -> BTreeMap<String, PositionUpdate> {
        updates
            .into_iter()
            .map(|(i, n)| {
                (
                    i.to_string(),
                    PositionUpdate {
                        instrument_id: i.into(),
                        net_qty: n.into(),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn a_zero_point_zero_zero_net_is_not_an_open_position() {
        // The legacy React bug: `net_qty !== "0"` is a STRING compare, so
        // "0.00" rendered as an open position. Every zero decision here goes
        // through Decimal.
        let rows = merge_positions(
            &[ledger("AAPL.US", "0.00")],
            &[broker("AAPL.US", "0")],
            &live_map(vec![("AAPL.US", "0.000")]),
        );
        assert!(rows.is_empty(), "a flat position must not render: {rows:?}");
    }

    #[test]
    fn a_negative_net_is_an_open_short() {
        let rows = merge_positions(&[ledger("SOXL.US", "-5")], &[], &BTreeMap::new());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].ledger_qty, "-5");
    }

    #[test]
    fn a_fractional_crypto_net_survives_verbatim() {
        let rows = merge_positions(&[ledger("BTC-USD.X", "0.00010000")], &[], &BTreeMap::new());
        assert_eq!(rows.len(), 1);
        // Displayed exactly as the ledger rendered it — never rounded, never
        // round-tripped through a float.
        assert_eq!(rows[0].ledger_qty, "0.00010000");
    }

    #[test]
    fn the_ledger_number_is_the_one_close_would_act_on() {
        // Finding I3. All three are carried; `ledger_qty` is the one the
        // server uses, so it is required, not optional.
        let rows = merge_positions(
            &[ledger("AAPL.US", "10")],
            &[broker("AAPL.US", "12")],
            &live_map(vec![("AAPL.US", "8")]),
        );
        assert_eq!(rows[0].ledger_qty, "10");
        assert_eq!(rows[0].broker_qty.as_deref(), Some("12"));
        assert_eq!(rows[0].live_qty.as_deref(), Some("8"));
    }

    #[test]
    fn a_ledger_broker_disagreement_is_flagged_and_both_numbers_survive() {
        let rows = merge_positions(
            &[ledger("AAPL.US", "10")],
            &[broker("AAPL.US", "12")],
            &BTreeMap::new(),
        );
        assert!(
            rows[0].broker_disagrees,
            "disagreement must be visible, not resolved"
        );
        assert_eq!(rows[0].ledger_qty, "10");
        assert_eq!(rows[0].broker_qty.as_deref(), Some("12"));
    }

    #[test]
    fn agreement_across_differing_scales_is_not_a_disagreement() {
        // "10" and "10.00" are the same position. A string compare would call
        // this a discrepancy and cry wolf on every crypto row.
        let rows = merge_positions(
            &[ledger("AAPL.US", "10")],
            &[broker("AAPL.US", "10.00")],
            &BTreeMap::new(),
        );
        assert!(!rows[0].broker_disagrees);
    }

    #[test]
    fn broker_disagrees_stays_silent_on_a_live_only_row_but_live_disagrees_catches_it() {
        // The bug this fixes: broker_disagrees only ever compares ledger vs
        // broker. A live-only instrument has no broker row, so
        // broker_disagrees compares (None, Some(0)) and stays false — a row
        // where the gateway's live net says "0.001" and the ledger has
        // nothing recorded would otherwise carry no warning at all.
        let rows = merge_positions(&[], &[], &live_map(vec![("BTC-USD.X", "0.001")]));
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].broker_disagrees);
        assert!(
            rows[0].live_disagrees,
            "ledger has nothing but live reports 0.001 — must be flagged"
        );
    }

    #[test]
    fn a_ledger_live_disagreement_is_flagged_independently_of_broker() {
        let rows = merge_positions(
            &[ledger("AAPL.US", "10")],
            &[],
            &live_map(vec![("AAPL.US", "8")]),
        );
        assert!(
            rows[0].live_disagrees,
            "ledger 10 vs live 8 must be visible"
        );
        assert_eq!(rows[0].ledger_qty, "10");
        assert_eq!(rows[0].live_qty.as_deref(), Some("8"));
    }

    #[test]
    fn ledger_live_agreement_across_differing_scales_is_not_a_disagreement() {
        // "10" and "10.00" are the same position — a string compare would
        // cry wolf on every crypto row here too.
        let rows = merge_positions(
            &[ledger("AAPL.US", "10")],
            &[],
            &live_map(vec![("AAPL.US", "10.00")]),
        );
        assert!(!rows[0].live_disagrees);
    }

    #[test]
    fn no_live_report_at_all_is_not_a_live_disagreement() {
        // The gateway's running net has no TTL and no reconciliation —
        // never having observed this instrument is normal, not alarming.
        let rows = merge_positions(&[ledger("AAPL.US", "10")], &[], &BTreeMap::new());
        assert!(!rows[0].live_disagrees);
    }

    #[test]
    fn an_instrument_only_the_broker_knows_about_still_appears() {
        // A position the ledger has no record of is the most alarming case
        // there is; dropping the row would hide it.
        let rows = merge_positions(&[], &[broker("TSLA.US", "3")], &BTreeMap::new());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].instrument_id, "TSLA.US");
        assert_eq!(rows[0].ledger_qty, "0");
        assert!(rows[0].broker_disagrees);
    }

    #[test]
    fn an_instrument_only_the_gateway_knows_about_still_appears() {
        let rows = merge_positions(&[], &[], &live_map(vec![("BTC-USD.X", "0.001")]));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].live_qty.as_deref(), Some("0.001"));
        assert_eq!(rows[0].broker_qty, None);
    }

    #[test]
    fn an_unparseable_quantity_keeps_the_row_and_flags_it() {
        // Fail loud. A number we cannot read is not a reason to hide a
        // position from the operator.
        let rows = merge_positions(
            &[ledger("AAPL.US", "not-a-number")],
            &[broker("AAPL.US", "10")],
            &BTreeMap::new(),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].ledger_qty, "not-a-number");
        assert!(rows[0].broker_disagrees);
    }

    #[test]
    fn broker_avg_price_rides_along_when_the_broker_has_the_row() {
        let rows = merge_positions(
            &[ledger("AAPL.US", "10")],
            &[broker("AAPL.US", "10")],
            &BTreeMap::new(),
        );
        assert_eq!(rows[0].avg_price.as_deref(), Some("100.00"));
        let rows = merge_positions(&[ledger("AAPL.US", "10")], &[], &BTreeMap::new());
        assert_eq!(rows[0].avg_price, None);
    }

    #[test]
    fn a_fresh_ledger_read_returns_the_instruments_own_net_verbatim() {
        let fresh = vec![ledger("AAPL.US", "10"), ledger("BTC-USD.X", "0.00100125")];
        // Verbatim, never reformatted -- the confirm-time staleness check
        // parses to compare, but the operator-facing message quotes this.
        assert_eq!(ledger_net_qty(&fresh, "BTC-USD.X"), "0.00100125");
        assert_eq!(ledger_net_qty(&fresh, "AAPL.US"), "10");
    }

    #[test]
    fn an_instrument_absent_from_the_fresh_ledger_reads_as_flat_not_unknown() {
        // core-api excludes zero nets, so a position closed out from under the
        // operator simply disappears. That must read as "0" -- a change the
        // staleness check refuses -- not as an absence it could wave through.
        assert_eq!(ledger_net_qty(&[], "AAPL.US"), "0");
        assert_eq!(ledger_net_qty(&[ledger("SPY.US", "1")], "AAPL.US"), "0");
    }

    #[test]
    fn rows_are_sorted_by_instrument_and_merging_is_idempotent() {
        let l = vec![ledger("SPY.US", "1"), ledger("AAPL.US", "1")];
        let rows = merge_positions(&l, &[], &BTreeMap::new());
        let ids: Vec<&str> = rows.iter().map(|r| r.instrument_id.as_str()).collect();
        assert_eq!(ids, vec!["AAPL.US", "SPY.US"]);
        assert_eq!(rows, merge_positions(&l, &[], &BTreeMap::new()));
    }
}
