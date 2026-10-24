//! Stage 1: the whole market, cheaply.
//!
//! Four pure steps over the session's whole-market bars and the two cheap
//! whole-market reads, in the design's order; in each step the first
//! failing rule is the symbol's drop reason:
//!
//! 1. [`bar_rules`], on the grouped bars of the session and the one before:
//!    `not_equity_symbol`, `held`, `price_below_floor`, `no_previous_close`,
//!    `move_too_extended`, `dollar_volume_below_floor`;
//! 2. [`broker_rule`], on the broker's active asset list:
//!    `not_tradable_at_broker`;
//! 3. [`facts_rules`], on the universe facts (`facts:universe`), only where
//!    a fact is present: `cap_tier_excluded`, `asset_class_excluded`,
//!    `blank_check`;
//! 4. [`shortlist`]: the survivors by session dollar volume, descending,
//!    then symbol; the first `IDEA_SWING_SHORTLIST` are kept and the rest
//!    drop as `below_shortlist`.
//!
//! The two reads fail open: a step given `None` (its source did not
//! answer) drops nothing and leaves the rows as they were. The caller
//! records the degraded marker (`degraded::asset_list_unavailable`,
//! `degraded::universe_facts_unavailable`).
//!
//! Every step's output is independent of its input's order: [`bar_rules`]
//! keeps one row per symbol by a fixed key and walks the market in symbol
//! order, and [`shortlist`] sorts, so the same market gives the same
//! shortlist and the same drops ledger.

use std::collections::{BTreeMap, HashMap, HashSet};

use rust_decimal::Decimal;

use context_sources::{DailyBar, ListedAsset};
use contracts::idea_ops::drop_reason;

use crate::config::SwingConfig;
use crate::facts::UniverseFacts;
use crate::filters;
use crate::universe::{change_pct, Drops};

/// What the broker's asset list says of a symbol that passed
/// [`broker_rule`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrokerFacts {
    /// Always `true` for a row that passed (an untradable one drops).
    pub tradable: bool,
    /// Only `Some(true)` admits a short setup; `None` is unknown.
    pub shortable: Option<bool>,
    /// Recorded, never required (the gate does not ask for it).
    pub easy_to_borrow: Option<bool>,
}

/// One symbol that survived stage 1 so far.
#[derive(Debug, Clone, PartialEq)]
pub struct Stage1Row {
    pub symbol: String,
    /// The session's close (grouped bars).
    pub close: Decimal,
    /// The previous session's close (grouped bars), always positive.
    pub prev_close: Decimal,
    /// Percent from `prev_close` to `close`.
    pub change_pct: Decimal,
    /// The session's volume, in shares.
    pub volume: Decimal,
    /// `close x volume`: the stage's sort key.
    pub dollar_volume: Decimal,
    /// Set by [`broker_rule`] when the asset list answered; `None` when it
    /// did not (or before that step).
    pub broker: Option<BrokerFacts>,
    /// Set by [`facts_rules`] when the facts answered and hold the symbol;
    /// `None` otherwise (or before that step).
    pub facts: Option<UniverseFacts>,
}

/// Step 1: the bar rules, over the session's whole-market bars (`today`)
/// and the session before's (`prev`). Rows come back in symbol order, the
/// order the market is walked in, so the drops are recorded in that order
/// whatever order the vendor sent.
///
/// Before any rule, each of `today` and `prev` is reduced to one row per
/// symbol ([`one_per_symbol`]): a vendor's repeated row neither makes the
/// change depend on which copy came last nor gives a symbol two rows (two
/// shortlist places, two candidates). Nothing is recorded for the copy
/// left out.
///
/// In order, the first failure is the drop reason:
/// - `not_equity_symbol`: not Alpaca's equity grammar (a preferred, a
///   warrant written with a dash, ...);
/// - `held`: the account holds it;
/// - `price_below_floor`: the close is below `cfg.min_price` (equal
///   passes);
/// - `no_previous_close`: no positive close for the session before;
/// - `move_too_extended`: |change %| above `cfg.max_abs_change_pct` (equal
///   passes);
/// - `dollar_volume_below_floor`: close x volume below
///   `cfg.min_dollar_volume` (equal passes).
pub fn bar_rules(
    today: &[DailyBar],
    prev: &[DailyBar],
    held: &HashSet<String>,
    cfg: &SwingConfig,
    drops: &mut Drops,
) -> Vec<Stage1Row> {
    let prev_close: HashMap<&str, Decimal> = one_per_symbol(prev)
        .into_iter()
        .map(|(sym, b)| (sym, b.close))
        .collect();

    let mut rows = Vec::new();
    // A BTreeMap's values come in symbol order.
    for b in one_per_symbol(today).into_values() {
        let sym = b.symbol.as_str();
        if !contracts::registry::is_equity_symbol(sym) {
            drops.record_drop(sym, drop_reason::NOT_EQUITY_SYMBOL);
            continue;
        }
        if held.contains(sym) {
            drops.record_drop(sym, drop_reason::HELD);
            continue;
        }
        if let Err(r) = filters::price_floor(b.close, cfg.min_price) {
            drops.record_drop(sym, r);
            continue;
        }
        let Some((prev, chg)) = prev_close
            .get(sym)
            .and_then(|p| change_pct(b.close, *p).map(|c| (*p, c)))
        else {
            drops.record_drop(sym, drop_reason::NO_PREVIOUS_CLOSE);
            continue;
        };
        if chg.abs() > cfg.max_abs_change_pct {
            drops.record_drop(sym, drop_reason::MOVE_TOO_EXTENDED);
            continue;
        }
        let dollar_volume = b.close * b.volume;
        if dollar_volume < cfg.min_dollar_volume {
            drops.record_drop(sym, drop_reason::DOLLAR_VOLUME_BELOW_FLOOR);
            continue;
        }
        rows.push(Stage1Row {
            symbol: b.symbol.clone(),
            close: b.close,
            prev_close: prev,
            change_pct: chg,
            volume: b.volume,
            dollar_volume,
            broker: None,
            facts: None,
        });
    }
    rows
}

/// One row per symbol, keyed by symbol. Of a symbol's repeated rows the
/// one kept has the highest volume, then the highest close. Stage 1 reads
/// only a row's close and volume, so the key is total over what it reads:
/// the copy kept, and every verdict on it, is the same whatever order the
/// copies came in. Shared with the dry run's rebuilt movers list
/// (`dryrun::replay`), so both read a repeated row the same way.
pub(crate) fn one_per_symbol(bars: &[DailyBar]) -> BTreeMap<&str, &DailyBar> {
    let mut by_symbol: BTreeMap<&str, &DailyBar> = BTreeMap::new();
    for b in bars {
        by_symbol
            .entry(b.symbol.as_str())
            .and_modify(|kept| {
                if (b.volume, b.close) > (kept.volume, kept.close) {
                    *kept = b;
                }
            })
            .or_insert(b);
    }
    by_symbol
}

/// The order of preference between two list entries for one symbol (the
/// list should hold each once): the more permissive wins, so the choice
/// does not depend on the vendor's order.
fn listing_key(a: &ListedAsset) -> (bool, Option<bool>, Option<bool>) {
    (a.tradable, a.shortable, a.easy_to_borrow)
}

/// Step 2: the broker's active US-equity list (one call per scan).
///
/// With the list (`Some`), a symbol absent from it, or listed as not
/// tradable, drops as `not_tradable_at_broker`; every other row gets its
/// [`BrokerFacts`]. Without it (`None`: the call failed) nothing drops and
/// every row's `broker` stays `None`, so no short setup is admitted that
/// scan.
pub fn broker_rule(
    rows: Vec<Stage1Row>,
    assets: Option<&[ListedAsset]>,
    drops: &mut Drops,
) -> Vec<Stage1Row> {
    let Some(assets) = assets else {
        return rows;
    };
    let mut listed: HashMap<&str, &ListedAsset> = HashMap::with_capacity(assets.len());
    for a in assets {
        listed
            .entry(a.symbol.as_str())
            .and_modify(|seen| {
                if listing_key(a) > listing_key(seen) {
                    *seen = a;
                }
            })
            .or_insert(a);
    }
    rows.into_iter()
        .filter_map(|mut row| match listed.get(row.symbol.as_str()) {
            Some(a) if a.tradable => {
                row.broker = Some(BrokerFacts {
                    tradable: true,
                    shortable: a.shortable,
                    easy_to_borrow: a.easy_to_borrow,
                });
                Some(row)
            }
            _ => {
                drops.record_drop(&row.symbol, drop_reason::NOT_TRADABLE_AT_BROKER);
                None
            }
        })
        .collect()
}

/// Step 3: the universe facts, read once for the rows that reach it.
///
/// With the facts (`Some`), each row the map holds gets them, and the rules
/// apply only to a fact that is present; in order:
/// - `cap_tier_excluded`: the cap tier is one of `cfg.excluded_cap_tiers`;
/// - `asset_class_excluded`: `cfg.asset_classes` is not empty and the
///   security type is not one of them;
/// - `blank_check`: the SIC code is one of `cfg.exclude_sic`.
///
/// Names compare without regard to case (and the SIC code trimmed). A
/// symbol the map does not hold, or a fact it lacks, is kept: Massive and
/// Alpaca spell some class shares differently, and a spelling must not cost
/// a name. Without the facts (`None`) nothing drops and `facts` stays
/// `None`. An empty list knob turns its rule off.
pub fn facts_rules(
    rows: Vec<Stage1Row>,
    facts: Option<&HashMap<String, UniverseFacts>>,
    cfg: &SwingConfig,
    drops: &mut Drops,
) -> Vec<Stage1Row> {
    let Some(facts) = facts else {
        return rows;
    };
    rows.into_iter()
        .filter_map(|mut row| {
            let Some(f) = facts.get(&row.symbol) else {
                return Some(row);
            };
            if let Err(reason) = facts_verdict(f, cfg) {
                drops.record_drop(&row.symbol, reason);
                return None;
            }
            row.facts = Some(f.clone());
            Some(row)
        })
        .collect()
}

/// The facts rules on one symbol's facts, the first failure first.
fn facts_verdict(f: &UniverseFacts, cfg: &SwingConfig) -> Result<(), &'static str> {
    let listed = |list: &[String], value: &str| list.iter().any(|x| x.eq_ignore_ascii_case(value));
    if let Some(tier) = f.cap_tier.as_deref() {
        if listed(&cfg.excluded_cap_tiers, tier.trim()) {
            return Err(drop_reason::CAP_TIER_EXCLUDED);
        }
    }
    if let Some(class) = f.asset_class.as_deref() {
        if !cfg.asset_classes.is_empty() && !listed(&cfg.asset_classes, class.trim()) {
            return Err(drop_reason::ASSET_CLASS_EXCLUDED);
        }
    }
    if let Some(sic) = f.sic_code.as_deref() {
        if cfg.exclude_sic.iter().any(|s| s.trim() == sic.trim()) {
            return Err(drop_reason::BLANK_CHECK);
        }
    }
    Ok(())
}

/// Step 4: the survivors by session dollar volume, descending, then by
/// symbol; the first `cfg.shortlist` are kept and the rest drop as
/// `below_shortlist`, in that order. Dollar volume reproduces from the
/// grouped bars alone and selects the liquid pool; it orders the shortlist,
/// and the setups select.
pub fn shortlist(mut rows: Vec<Stage1Row>, cfg: &SwingConfig, drops: &mut Drops) -> Vec<Stage1Row> {
    rows.sort_by(|a, b| {
        b.dollar_volume
            .cmp(&a.dollar_volume)
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    for cut in rows.iter().skip(cfg.shortlist) {
        drops.record_drop(&cut.symbol, drop_reason::BELOW_SHORTLIST);
    }
    rows.truncate(cfg.shortlist);
    rows
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use chrono::NaiveDate;
    use rust_decimal_macros::dec;

    use super::*;
    use crate::config::MAX_SWING_SHORTLIST;
    use contracts::idea_ops::degraded;

    fn cfg() -> SwingConfig {
        SwingConfig::defaults()
    }

    fn bar(sym: &str, close: Decimal, volume: Decimal) -> DailyBar {
        DailyBar {
            symbol: sym.into(),
            session: NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(),
            open: close,
            high: close,
            low: close,
            close,
            volume,
            vwap: None,
            trades: None,
        }
    }

    /// A row as [`bar_rules`] builds it: close 50, previous close 49.
    fn row(sym: &str, dollar_volume: Decimal) -> Stage1Row {
        Stage1Row {
            symbol: sym.into(),
            close: dec!(50),
            prev_close: dec!(49),
            change_pct: change_pct(dec!(50), dec!(49)).unwrap(),
            volume: dollar_volume / dec!(50),
            dollar_volume,
            broker: None,
            facts: None,
        }
    }

    fn listed(sym: &str, tradable: bool, shortable: Option<bool>) -> ListedAsset {
        ListedAsset {
            symbol: sym.into(),
            exchange: "NASDAQ".into(),
            tradable,
            name: None,
            shortable,
            easy_to_borrow: shortable,
        }
    }

    fn facts(
        cap_tier: Option<&str>,
        asset_class: Option<&str>,
        sic_code: Option<&str>,
    ) -> UniverseFacts {
        UniverseFacts {
            as_of: NaiveDate::from_ymd_opt(2026, 9, 30).unwrap(),
            exchange: Some("NASDAQ".into()),
            asset_class: asset_class.map(String::from),
            market_cap_usd: None,
            shares_outstanding: None,
            cap_tier: cap_tier.map(String::from),
            sic_code: sic_code.map(String::from),
            adv20: None,
        }
    }

    fn symbols(rows: &[Stage1Row]) -> Vec<&str> {
        rows.iter().map(|r| r.symbol.as_str()).collect()
    }

    fn trace(drops: &Drops) -> Vec<(&str, &'static str)> {
        drops
            .trace()
            .iter()
            .map(|(s, r)| (s.as_str(), *r))
            .collect()
    }

    /// The counts are exactly the trace aggregated by reason, plus any
    /// degraded marker: nothing is counted that cannot be explained.
    fn assert_ledger_adds_up(drops: &Drops) {
        let mut from_trace: BTreeMap<String, i64> = BTreeMap::new();
        for (_, reason) in drops.trace() {
            *from_trace.entry(reason.to_string()).or_default() += 1;
        }
        for (key, n) in drops.counts() {
            if degraded::ALL.contains(&key.as_str()) {
                from_trace.insert(key.clone(), *n);
            }
        }
        assert_eq!(&from_trace, drops.counts());
    }

    /// $20M of volume at $50: exactly the default dollar-volume floor.
    const AT_FLOOR: Decimal = dec!(400000);

    #[test]
    fn each_bar_rule_drops_with_its_own_reason() {
        let today = vec![
            bar("ABR-PD", dec!(25), dec!(9000000)),
            bar("HELD", dec!(50), dec!(9000000)),
            bar("PENNY", dec!(4.99), dec!(90000000)),
            bar("NEW", dec!(50), dec!(9000000)),
            bar("ZERO", dec!(50), dec!(9000000)),
            bar("JUMP", dec!(56.5), dec!(9000000)),
            bar("THIN", dec!(50), dec!(399999)),
            bar("KEEP", dec!(50), AT_FLOOR),
        ];
        let prev = vec![
            bar("ABR-PD", dec!(25), dec!(1)),
            bar("HELD", dec!(50), dec!(1)),
            bar("PENNY", dec!(4.99), dec!(1)),
            bar("ZERO", dec!(0), dec!(1)),
            bar("JUMP", dec!(50), dec!(1)),
            bar("THIN", dec!(50), dec!(1)),
            bar("KEEP", dec!(49), dec!(1)),
        ];
        let held: HashSet<String> = ["HELD".to_string()].into();
        let mut drops = Drops::new();
        let rows = bar_rules(&today, &prev, &held, &cfg(), &mut drops);

        assert_eq!(symbols(&rows), ["KEEP"]);
        let keep = &rows[0];
        assert_eq!(
            (keep.close, keep.prev_close, keep.volume, keep.dollar_volume),
            (dec!(50), dec!(49), AT_FLOOR, dec!(20000000))
        );
        assert_eq!(keep.change_pct, change_pct(dec!(50), dec!(49)).unwrap());
        assert_eq!((keep.broker, keep.facts.clone()), (None, None));
        // In symbol order, the order the market is walked in.
        assert_eq!(
            trace(&drops),
            [
                ("ABR-PD", drop_reason::NOT_EQUITY_SYMBOL),
                ("HELD", drop_reason::HELD),
                ("JUMP", drop_reason::MOVE_TOO_EXTENDED),
                ("NEW", drop_reason::NO_PREVIOUS_CLOSE),
                ("PENNY", drop_reason::PRICE_BELOW_FLOOR),
                ("THIN", drop_reason::DOLLAR_VOLUME_BELOW_FLOOR),
                ("ZERO", drop_reason::NO_PREVIOUS_CLOSE),
            ]
        );
        assert_ledger_adds_up(&drops);
    }

    /// One symbol failing several rules is dropped for the first only.
    #[test]
    fn the_first_failing_bar_rule_is_the_reason() {
        let cases = [
            // A held preferred: the grammar first.
            (
                "ABR-PD",
                true,
                dec!(1),
                None,
                dec!(1),
                drop_reason::NOT_EQUITY_SYMBOL,
            ),
            // Held and a penny: held first.
            (
                "HP",
                true,
                dec!(1),
                Some(dec!(1)),
                dec!(1),
                drop_reason::HELD,
            ),
            // A penny with no history: the price first.
            (
                "PN",
                false,
                dec!(1),
                None,
                dec!(1),
                drop_reason::PRICE_BELOW_FLOOR,
            ),
            // No history and thin: the history first.
            (
                "NT",
                false,
                dec!(50),
                None,
                dec!(1),
                drop_reason::NO_PREVIOUS_CLOSE,
            ),
            // A frenzy that is also thin: the move first.
            (
                "FT",
                false,
                dec!(80),
                Some(dec!(50)),
                dec!(1),
                drop_reason::MOVE_TOO_EXTENDED,
            ),
        ];
        for (sym, is_held, close, prev_close, volume, reason) in cases {
            let today = [bar(sym, close, volume)];
            let prev: Vec<DailyBar> = prev_close
                .map(|p| bar(sym, p, dec!(1)))
                .into_iter()
                .collect();
            let held: HashSet<String> = if is_held {
                [sym.to_string()].into()
            } else {
                HashSet::new()
            };
            let mut drops = Drops::new();
            assert!(bar_rules(&today, &prev, &held, &cfg(), &mut drops).is_empty());
            assert_eq!(drops.explain(sym), [reason], "{sym}");
        }
    }

    #[test]
    fn each_bar_threshold_passes_at_its_value_and_drops_just_past_it() {
        let run = |close: Decimal, prev_close: Decimal, volume: Decimal| {
            let mut drops = Drops::new();
            let rows = bar_rules(
                &[bar("X", close, volume)],
                &[bar("X", prev_close, dec!(1))],
                &HashSet::new(),
                &cfg(),
                &mut drops,
            );
            match rows.len() {
                1 => Ok(()),
                _ => Err(drops.explain("X")[0]),
            }
        };
        let plenty = dec!(10000000);
        // The $5 floor.
        assert_eq!(run(dec!(5), dec!(5), plenty), Ok(()));
        assert_eq!(
            run(dec!(4.9999), dec!(4.9999), plenty),
            Err(drop_reason::PRICE_BELOW_FLOOR)
        );
        // |12%|, up and down.
        assert_eq!(run(dec!(56), dec!(50), plenty), Ok(()));
        assert_eq!(run(dec!(44), dec!(50), plenty), Ok(()));
        assert_eq!(
            run(dec!(56.01), dec!(50), plenty),
            Err(drop_reason::MOVE_TOO_EXTENDED)
        );
        assert_eq!(
            run(dec!(43.99), dec!(50), plenty),
            Err(drop_reason::MOVE_TOO_EXTENDED)
        );
        // $20M of dollar volume.
        assert_eq!(run(dec!(50), dec!(50), AT_FLOOR), Ok(()));
        assert_eq!(
            run(dec!(50), dec!(50), dec!(399999.99)),
            Err(drop_reason::DOLLAR_VOLUME_BELOW_FLOOR)
        );
    }

    /// Each threshold set away from its default, with a row between the
    /// two: MOVE's +5.26% is over the configured 1% and under the default
    /// 12%, so only the configured cap drops it.
    #[test]
    fn the_bar_thresholds_are_the_configs() {
        let mut c = cfg();
        c.min_price = dec!(60);
        c.max_abs_change_pct = dec!(1);
        c.min_dollar_volume = dec!(1);
        let today = [
            bar("LOW", dec!(59), dec!(1000)),
            bar("MOVE", dec!(70), dec!(1000)),
            bar("OK", dec!(70.5), dec!(1)),
        ];
        let prev = [
            bar("LOW", dec!(59), dec!(1)),
            bar("MOVE", dec!(66.5), dec!(1)),
            bar("OK", dec!(70), dec!(1)),
        ];
        let moved = change_pct(dec!(70), dec!(66.5)).unwrap();
        assert!(c.max_abs_change_pct < moved && moved < cfg().max_abs_change_pct);
        let mut drops = Drops::new();
        let rows = bar_rules(&today, &prev, &HashSet::new(), &c, &mut drops);
        assert_eq!(symbols(&rows), ["OK"]);
        assert_eq!(drops.explain("LOW"), [drop_reason::PRICE_BELOW_FLOOR]);
        assert_eq!(drops.explain("MOVE"), [drop_reason::MOVE_TOO_EXTENDED]);
    }

    /// A symbol the vendor repeats, in `today` or in `prev`, gets one row
    /// in any order: the copy with the most volume, then the highest close.
    /// Nothing is recorded for a copy left out, even one that alone would
    /// have dropped.
    #[test]
    fn a_repeated_row_is_one_row_whatever_order_the_copies_came_in() {
        // DUP today: the most volume wins (51 x 400k = $20.4M would also
        // pass, and so would change the row); the thin copy alone would drop
        // as dollar_volume_below_floor.
        let dup_today = [
            bar("DUP", dec!(50.5), dec!(1000000)),
            bar("DUP", dec!(51), dec!(400000)),
            bar("DUP", dec!(50.5), dec!(10)),
        ];
        // DUP before: 50 on the most volume (+1%, kept), not 44 (+14.8%,
        // move_too_extended).
        let dup_prev = [
            bar("DUP", dec!(50), dec!(5000000)),
            bar("DUP", dec!(44), dec!(1000000)),
        ];
        // TIE today: equal volumes, so the higher close.
        let tie_today = [
            bar("TIE", dec!(50), dec!(1000000)),
            bar("TIE", dec!(52), dec!(1000000)),
        ];
        // TIE before: equal volumes, so the higher close (+4%, not +6.1%
        // against 49).
        let tie_prev = [bar("TIE", dec!(49), dec!(1)), bar("TIE", dec!(50), dec!(1))];
        let orders = |xs: &[DailyBar]| -> Vec<Vec<DailyBar>> {
            let mut reversed = xs.to_vec();
            reversed.reverse();
            vec![xs.to_vec(), reversed]
        };
        let run = |today: Vec<DailyBar>, prev: Vec<DailyBar>| {
            let mut drops = Drops::new();
            let rows = bar_rules(&today, &prev, &HashSet::new(), &cfg(), &mut drops);
            (rows, drops)
        };

        let mut runs = 0;
        for dt in orders(&dup_today) {
            for dp in orders(&dup_prev) {
                for tt in orders(&tie_today) {
                    for tp in orders(&tie_prev) {
                        // TIE's copies around DUP's, so neither symbol's
                        // copies are adjacent.
                        let today: Vec<DailyBar> = tt
                            .iter()
                            .take(1)
                            .chain(&dt)
                            .chain(tt.iter().skip(1))
                            .cloned()
                            .collect();
                        let prev: Vec<DailyBar> = tp
                            .iter()
                            .take(1)
                            .chain(&dp)
                            .chain(tp.iter().skip(1))
                            .cloned()
                            .collect();
                        let (rows, drops) = run(today, prev);
                        assert_eq!(symbols(&rows), ["DUP", "TIE"]);
                        let dup = &rows[0];
                        assert_eq!(
                            (dup.close, dup.prev_close, dup.volume),
                            (dec!(50.5), dec!(50), dec!(1000000))
                        );
                        assert_eq!(dup.change_pct, change_pct(dec!(50.5), dec!(50)).unwrap());
                        assert_eq!(dup.dollar_volume, dec!(50500000));
                        let tie = &rows[1];
                        assert_eq!(
                            (tie.close, tie.prev_close, tie.volume),
                            (dec!(52), dec!(50), dec!(1000000))
                        );
                        assert!(drops.trace().is_empty(), "{:?}", drops.trace());
                        assert!(drops.counts().is_empty());
                        runs += 1;
                    }
                }
            }
        }
        assert_eq!(runs, 16);
    }

    #[test]
    fn the_broker_rule_keeps_only_tradable_listed_names_and_records_what_it_says() {
        let rows = vec![
            row("SHRT", dec!(100000000)),
            row("LONG", dec!(100000000)),
            row("UNKN", dec!(100000000)),
            row("HALT", dec!(100000000)),
            row("GONE", dec!(100000000)),
        ];
        let assets = vec![
            listed("SHRT", true, Some(true)),
            listed("LONG", true, Some(false)),
            listed("UNKN", true, None),
            listed("HALT", false, Some(true)),
            listed("OTHER", true, Some(true)),
        ];
        let mut drops = Drops::new();
        let kept = broker_rule(rows, Some(&assets), &mut drops);
        assert_eq!(symbols(&kept), ["SHRT", "LONG", "UNKN"]);
        let broker: Vec<BrokerFacts> = kept.iter().map(|r| r.broker.unwrap()).collect();
        assert_eq!(
            broker,
            [
                BrokerFacts {
                    tradable: true,
                    shortable: Some(true),
                    easy_to_borrow: Some(true)
                },
                BrokerFacts {
                    tradable: true,
                    shortable: Some(false),
                    easy_to_borrow: Some(false)
                },
                BrokerFacts {
                    tradable: true,
                    shortable: None,
                    easy_to_borrow: None
                },
            ]
        );
        assert_eq!(
            trace(&drops),
            [
                ("HALT", drop_reason::NOT_TRADABLE_AT_BROKER),
                ("GONE", drop_reason::NOT_TRADABLE_AT_BROKER),
            ]
        );
        assert_ledger_adds_up(&drops);
    }

    /// The list did not answer: nothing drops and nothing is known, so no
    /// short can be admitted downstream.
    #[test]
    fn without_the_asset_list_nothing_drops() {
        let rows = vec![row("AAA", dec!(100000000)), row("BBB", dec!(100000000))];
        let mut drops = Drops::new();
        let kept = broker_rule(rows.clone(), None, &mut drops);
        assert_eq!(kept, rows);
        assert!(kept.iter().all(|r| r.broker.is_none()));
        assert!(drops.counts().is_empty());
        // An empty list that did answer is a list: every name is absent.
        let kept = broker_rule(rows, Some(&[]), &mut drops);
        assert!(kept.is_empty());
        assert_eq!(drops.count(drop_reason::NOT_TRADABLE_AT_BROKER), 2);
    }

    /// A symbol listed twice reads the same whatever order the list came
    /// in: the more permissive entry.
    #[test]
    fn a_symbol_listed_twice_reads_the_same_in_any_order() {
        let a = listed("DUP", false, None);
        let b = listed("DUP", true, Some(true));
        for assets in [vec![a.clone(), b.clone()], vec![b, a]] {
            let mut drops = Drops::new();
            let kept = broker_rule(vec![row("DUP", dec!(100000000))], Some(&assets), &mut drops);
            assert_eq!(kept[0].broker.unwrap().shortable, Some(true));
        }
    }

    #[test]
    fn each_facts_rule_drops_with_its_own_reason_where_the_fact_is_present() {
        let rows: Vec<Stage1Row> = ["NANO", "WARR", "SPAC", "ETF", "BARE", "ABSENT", "ADR"]
            .into_iter()
            .map(|s| row(s, dec!(100000000)))
            .collect();
        let map: HashMap<String, UniverseFacts> = [
            ("NANO", facts(Some("nano"), Some("CS"), Some("3674"))),
            ("WARR", facts(Some("small"), Some("WARRANT"), None)),
            ("SPAC", facts(Some("small"), Some("CS"), Some("6770"))),
            ("ETF", facts(None, Some("ETF"), None)),
            ("BARE", facts(None, None, None)),
            ("ADR", facts(Some("large"), Some("ADRC"), Some("3674"))),
        ]
        .into_iter()
        .map(|(s, f)| (s.to_string(), f))
        .collect();
        let mut drops = Drops::new();
        let kept = facts_rules(rows, Some(&map), &cfg(), &mut drops);
        assert_eq!(symbols(&kept), ["ETF", "BARE", "ABSENT", "ADR"]);
        assert_eq!(
            trace(&drops),
            [
                ("NANO", drop_reason::CAP_TIER_EXCLUDED),
                ("WARR", drop_reason::ASSET_CLASS_EXCLUDED),
                ("SPAC", drop_reason::BLANK_CHECK),
            ]
        );
        // The facts ride on each kept row the map holds; an absent symbol
        // is kept without them.
        assert_eq!(kept[0].facts, Some(map["ETF"].clone()));
        assert_eq!(kept[1].facts, Some(map["BARE"].clone()));
        assert_eq!(kept[2].facts, None);
        assert_eq!(kept[3].facts, Some(map["ADR"].clone()));
        assert_ledger_adds_up(&drops);
    }

    /// A nano-cap warrant of a blank-check company drops as a nano cap; a
    /// large warrant of one as a warrant.
    #[test]
    fn the_first_failing_facts_rule_is_the_reason() {
        let cases = [
            (
                facts(Some("nano"), Some("WARRANT"), Some("6770")),
                drop_reason::CAP_TIER_EXCLUDED,
            ),
            (
                facts(Some("large"), Some("WARRANT"), Some("6770")),
                drop_reason::ASSET_CLASS_EXCLUDED,
            ),
            (
                facts(Some("large"), Some("CS"), Some("6770")),
                drop_reason::BLANK_CHECK,
            ),
            (facts(None, None, Some("6770")), drop_reason::BLANK_CHECK),
        ];
        for (f, reason) in cases {
            let map = HashMap::from([("X".to_string(), f.clone())]);
            let mut drops = Drops::new();
            let kept = facts_rules(
                vec![row("X", dec!(100000000))],
                Some(&map),
                &cfg(),
                &mut drops,
            );
            assert!(kept.is_empty(), "{f:?}");
            assert_eq!(drops.explain("X"), [reason], "{f:?}");
        }
    }

    #[test]
    fn the_facts_rules_ignore_case_and_an_empty_list_is_off() {
        let map = HashMap::from([
            (
                "UP".to_string(),
                facts(Some("MICRO"), Some("cs"), Some(" 6770 ")),
            ),
            (
                "ETF".to_string(),
                facts(Some("mid"), Some("ETF"), Some("6726")),
            ),
        ]);
        let rows = || vec![row("UP", dec!(100000000)), row("ETF", dec!(100000000))];

        let mut drops = Drops::new();
        let kept = facts_rules(rows(), Some(&map), &cfg(), &mut drops);
        assert_eq!(symbols(&kept), ["ETF"]);
        assert_eq!(drops.explain("UP"), [drop_reason::CAP_TIER_EXCLUDED]);

        // Every list emptied: no facts rule left.
        let mut off = cfg();
        off.excluded_cap_tiers.clear();
        off.asset_classes.clear();
        off.exclude_sic.clear();
        let mut drops = Drops::new();
        let kept = facts_rules(rows(), Some(&map), &off, &mut drops);
        assert_eq!(symbols(&kept), ["UP", "ETF"]);
        assert!(drops.counts().is_empty());

        // ETFs left out of the kept classes are excluded.
        let mut no_etf = cfg();
        no_etf.asset_classes = vec!["CS".into(), "ADRC".into()];
        no_etf.excluded_cap_tiers.clear();
        no_etf.exclude_sic.clear();
        let mut drops = Drops::new();
        let kept = facts_rules(rows(), Some(&map), &no_etf, &mut drops);
        assert_eq!(symbols(&kept), ["UP"]);
        assert_eq!(drops.explain("ETF"), [drop_reason::ASSET_CLASS_EXCLUDED]);

        // Rows that reach the rule under test, every rule before it passed:
        // a large cap's lowercase class is a listed class, kept; a large
        // CS's padded SIC code is the listed one, a blank check.
        let map = HashMap::from([
            ("LOWER".to_string(), facts(Some("large"), Some("cs"), None)),
            (
                "PADDED".to_string(),
                facts(Some("large"), Some("CS"), Some(" 6770 ")),
            ),
        ]);
        let mut drops = Drops::new();
        let kept = facts_rules(
            vec![
                row("LOWER", dec!(100000000)),
                row("PADDED", dec!(100000000)),
            ],
            Some(&map),
            &cfg(),
            &mut drops,
        );
        assert_eq!(symbols(&kept), ["LOWER"]);
        assert!(drops.explain("LOWER").is_empty());
        assert_eq!(drops.explain("PADDED"), [drop_reason::BLANK_CHECK]);
    }

    /// The facts did not answer: nothing drops and no facts are recorded.
    #[test]
    fn without_the_facts_nothing_drops() {
        let rows = vec![row("AAA", dec!(100000000)), row("BBB", dec!(100000000))];
        let mut drops = Drops::new();
        let kept = facts_rules(rows.clone(), None, &cfg(), &mut drops);
        assert_eq!(kept, rows);
        assert!(drops.counts().is_empty());
        // An answer holding none of these rows keeps everyone too. (A hash
        // holding none of a whole request is missing, and its read is an
        // error, `facts::read_hmget`: then this step is given `None`.)
        let kept = facts_rules(rows.clone(), Some(&HashMap::new()), &cfg(), &mut drops);
        assert_eq!(kept, rows);
        assert!(drops.counts().is_empty());
    }

    #[test]
    fn the_shortlist_is_the_most_dollar_volume_then_symbol_cut_at_its_size() {
        let mut c = cfg();
        c.shortlist = 3;
        let rows = vec![
            row("CCC", dec!(30000000)),
            row("AAA", dec!(90000000)),
            row("BBB", dec!(30000000)),
            row("DDD", dec!(20000000)),
            row("EEE", dec!(50000000)),
        ];
        let mut drops = Drops::new();
        let kept = shortlist(rows, &c, &mut drops);
        assert_eq!(symbols(&kept), ["AAA", "EEE", "BBB"]);
        assert_eq!(
            trace(&drops),
            [
                ("CCC", drop_reason::BELOW_SHORTLIST),
                ("DDD", drop_reason::BELOW_SHORTLIST),
            ]
        );
        assert_ledger_adds_up(&drops);

        // Room for all: nothing is cut, and they still come sorted.
        c.shortlist = 300;
        let mut drops = Drops::new();
        let kept = shortlist(vec![row("B", dec!(1)), row("A", dec!(2))], &c, &mut drops);
        assert_eq!(symbols(&kept), ["A", "B"]);
        assert!(drops.counts().is_empty());
    }

    /// The four steps over a market, as the funnel runs them.
    fn stage1(
        today: &[DailyBar],
        prev: &[DailyBar],
        assets: Option<&[ListedAsset]>,
        facts: Option<&HashMap<String, UniverseFacts>>,
        cfg: &SwingConfig,
    ) -> (Vec<Stage1Row>, Drops) {
        let mut drops = Drops::new();
        let rows = bar_rules(today, prev, &HashSet::new(), cfg, &mut drops);
        let rows = broker_rule(rows, assets, &mut drops);
        let rows = facts_rules(rows, facts, cfg, &mut drops);
        (shortlist(rows, cfg, &mut drops), drops)
    }

    /// A fixed permutation (no RNG in tests): every `k`th element first.
    fn shuffled<T: Clone>(xs: &[T], k: usize) -> Vec<T> {
        (0..k)
            .flat_map(|start| xs.iter().skip(start).step_by(k).cloned())
            .collect()
    }

    /// The same market in any order gives the same shortlist and the same
    /// ledger, trace included.
    #[test]
    fn stage_1_does_not_depend_on_input_order() {
        let mut c = cfg();
        c.shortlist = 4;
        let names = ["AA", "BB", "CC", "DD", "EE", "FF", "GG", "HH", "II", "JJ"];
        let today: Vec<DailyBar> = names
            .iter()
            .enumerate()
            .map(|(i, s)| bar(s, dec!(50), Decimal::from(400_000 + (i % 4) * 100_000)))
            .collect();
        let prev: Vec<DailyBar> = names.iter().map(|s| bar(s, dec!(49), dec!(1))).collect();
        let assets: Vec<ListedAsset> = names
            .iter()
            .filter(|s| **s != "CC")
            .map(|s| listed(s, true, Some(true)))
            .collect();
        let map = HashMap::from([("DD".to_string(), facts(Some("nano"), None, None))]);

        let (want, want_drops) = stage1(&today, &prev, Some(assets.as_slice()), Some(&map), &c);
        // $35M, $30M, then the first two of three at $25M by symbol; CC is
        // not listed and DD is a nano cap.
        assert_eq!(symbols(&want), ["HH", "GG", "BB", "FF"]);
        assert_eq!(
            want_drops.explain("CC"),
            [drop_reason::NOT_TRADABLE_AT_BROKER]
        );
        assert_eq!(want_drops.explain("DD"), [drop_reason::CAP_TIER_EXCLUDED]);
        assert_eq!(want_drops.count(drop_reason::BELOW_SHORTLIST), 4);
        for k in [2, 3, 7] {
            let mut t = shuffled(&today, k);
            t.reverse();
            let a = shuffled(&assets, k);
            let (got, drops) = stage1(&t, &shuffled(&prev, k), Some(a.as_slice()), Some(&map), &c);
            assert_eq!(got, want, "k={k}");
            assert_eq!(drops, want_drops, "k={k}");
        }
    }

    /// On the captured whole market (2026-10-01, the day before set to each
    /// row's open so the change is the session's own move): every row is
    /// kept or dropped exactly once, and every kept row meets the bar rules.
    #[test]
    fn on_the_captured_market_every_row_is_kept_or_dropped_once() {
        let today = context_sources::fixtures::grouped_daily();
        let prev: Vec<DailyBar> = today
            .iter()
            .map(|b| DailyBar {
                close: b.open,
                ..b.clone()
            })
            .collect();
        // The most the config allows, which the captured market fills
        // with names to spare (`below_shortlist` below).
        let mut c = cfg();
        c.shortlist = MAX_SWING_SHORTLIST;
        let (kept, drops) = stage1(&today, &prev, None, None, &c);
        let dropped: i64 = drops.counts().values().sum();
        assert_eq!(kept.len() as i64 + dropped, today.len() as i64);
        assert_eq!(kept.len(), c.shortlist, "the captured market fills it");
        assert!(kept.windows(2).all(|w| {
            w[0].dollar_volume > w[1].dollar_volume
                || (w[0].dollar_volume == w[1].dollar_volume && w[0].symbol < w[1].symbol)
        }));
        for r in &kept {
            assert!(r.close >= c.min_price, "{}", r.symbol);
            assert!(r.change_pct.abs() <= c.max_abs_change_pct, "{}", r.symbol);
            assert!(r.dollar_volume >= c.min_dollar_volume, "{}", r.symbol);
            assert_eq!(r.dollar_volume, r.close * r.volume);
        }
        for reason in [
            drop_reason::NOT_EQUITY_SYMBOL,
            drop_reason::PRICE_BELOW_FLOOR,
            drop_reason::MOVE_TOO_EXTENDED,
            drop_reason::DOLLAR_VOLUME_BELOW_FLOOR,
            drop_reason::BELOW_SHORTLIST,
        ] {
            assert!(drops.count(reason) > 0, "{reason}");
        }
        assert_ledger_adds_up(&drops);
    }
}
