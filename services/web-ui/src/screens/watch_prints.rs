//! The index's stocks' prints today (W8, operator 2026-12-03: "Collect and
//! show only"): how much of each stock's volume printed off-exchange (FINRA's
//! reporting facilities, where dark pools and internalizers report), and its
//! block prints. A print has no side: unusual, never which way. Display only:
//! nothing scores, alerts on or recommends from these.

use std::collections::BTreeMap;

use dioxus::prelude::*;
use rust_decimal::Decimal;

use contracts::watch::{PrintStats, PrintsReport};

use crate::components::idea_status::ago;
use crate::components::ui::use_tick;

/// Fewer trades than this and a stock's off-exchange share is a low
/// sample: shown greyed, left out of the index-weighted share. After a
/// restart in thin overnight trading, three names read 100% off-exchange
/// on a handful of prints (operator review 2026-12-16).
pub const MIN_TRADES: u64 = 50;

/// Whether a stock's counts are too few to read a share from.
pub fn low_sample(s: &PrintStats) -> bool {
    s.trades < MIN_TRADES
}

fn share(part: Decimal, whole: Decimal) -> Option<Decimal> {
    (!whole.is_zero()).then(|| (part / whole * Decimal::ONE_HUNDRED).round_dp(1))
}

/// The off-exchange share of the index's volume, each stock's share weighted
/// by its index weight, over the stocks with volume today and enough
/// trades ([`MIN_TRADES`]); with the weight covered.
pub fn weighted_share(
    stats: &[PrintStats],
    weights: &BTreeMap<String, Decimal>,
) -> Option<(Decimal, Decimal)> {
    let (mut sum, mut w_sum) = (Decimal::ZERO, Decimal::ZERO);
    for s in stats.iter().filter(|s| !low_sample(s)) {
        let (Some(sh), Some(w)) = (
            share(s.off_exchange_volume, s.volume),
            weights.get(&s.symbol),
        ) else {
            continue;
        };
        sum += sh * w;
        w_sum += w;
    }
    let total: Decimal = weights.values().copied().sum();
    (!w_sum.is_zero()).then(|| {
        (
            (sum / w_sum).round_dp(1),
            share(w_sum, total).unwrap_or_default(),
        )
    })
}

/// Whole dollars in millions, one place: "$12.3M".
fn millions(d: Decimal) -> String {
    format!("${}M", (d / Decimal::from(1_000_000)).round_dp(1))
}

#[component]
pub fn PrintsPanel(weights: BTreeMap<String, Decimal>) -> Element {
    let mut report = use_resource(crate::api::watch_prints);
    let tick = use_tick(60_000);
    let mut first = use_signal(|| true);
    use_effect(move || {
        let _ = tick();
        if *first.peek() {
            first.set(false);
            return;
        }
        report.restart();
    });
    let now = crate::components::ui::now_ns();
    rsx! {
        section { class: "mt-4 rounded-xl border border-slate-200 bg-white p-4",
            div { class: "mb-1 flex items-center gap-2",
                h2 { class: "text-sm font-semibold text-slate-800", "Off-exchange prints today" }
                crate::components::ui::DisplayOnly { why: "Nothing scores, alerts or recommends from it.".to_string() }
            }
            p { class: "mb-2 text-xs text-slate-500",
                "Every SIP trade in the index's stocks: the share printed off-exchange (FINRA's reporting facilities: dark pools and internalizers), and blocks. A print has no side, so this says something is unusual, never which way."
            }
            match report() {
                None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                Some(Err(_)) => rsx! {
                    p { class: "rounded-md bg-amber-50 p-2 text-sm text-amber-800",
                        "Could not read the print counts. This is unknown, not \"no prints\"."
                    }
                },
                Some(Ok(r)) => rsx! { PrintsTable { report: r.clone(), weights: weights.clone(), now } },
            }
        }
    }
}

#[component]
fn PrintsTable(report: PrintsReport, weights: BTreeMap<String, Decimal>, now: i64) -> Element {
    let mut rows = report.symbols.clone();
    rows.sort_by(|a, b| {
        weights
            .get(&b.symbol)
            .cmp(&weights.get(&a.symbol))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    let index = weighted_share(&report.symbols, &weights);
    let since = report
        .counting_since_ns
        .map(|t| format!("{} ago", ago(now, t)))
        .unwrap_or_else(|| "no prints yet".into());
    let day = report.day.clone().unwrap_or_default();
    let block = millions(report.block_notional_usd);
    rsx! {
        div { class: "mb-2 flex flex-wrap gap-x-4 font-mono text-xs text-slate-700",
            span { "Day {day}" }
            span { "Counting since {since} (a restart counts from then)" }
            span { "Block: {block}+" }
            if let Some((sh, cov)) = index {
                span { class: "font-semibold", "Index-weighted off-exchange share {sh}% ({cov}% of the weight)" }
            } else if !rows.is_empty() {
                span { class: "text-slate-500", "Index-weighted share: too few trades yet" }
            }
        }
        if rows.is_empty() {
            p { class: "text-sm text-slate-500", "No prints counted yet today." }
        } else {
            div { class: "overflow-x-auto",
                table { class: "w-full text-left text-xs",
                    thead {
                        tr { class: "border-b border-slate-200 text-slate-500",
                            th { class: "py-1 pr-3", "Stock" }
                            th { class: "py-1 pr-3 text-right", "Weight" }
                            th { class: "py-1 pr-3 text-right", "Off-exchange share" }
                            th { class: "py-1 pr-3 text-right", "Blocks (off-exch.)" }
                            th { class: "py-1 pr-3 text-right", "Block $" }
                            th { class: "py-1 pr-3", "Largest block" }
                        }
                    }
                    tbody {
                        for s in rows {
                            {
                                let w = weights.get(&s.symbol).map(|w| format!("{w}%")).unwrap_or_default();
                                let thin = low_sample(&s);
                                let sh = share(s.off_exchange_volume, s.volume)
                                    .map(|d| format!("{d}%"))
                                    .unwrap_or_else(|| "—".into());
                                let largest = s
                                    .largest_blocks
                                    .first()
                                    .map(|b| {
                                        let venue = if b.exchange == "D" { "off-exch." } else { b.exchange.as_str() };
                                        format!("{} @ {} {venue}, {} ago", b.size, b.price, ago(now, b.at_ns))
                                    })
                                    .unwrap_or_else(|| "—".into());
                                let notional = millions(s.block_notional);
                                rsx! {
                                    tr { key: "{s.symbol}", class: "border-b border-slate-100",
                                        td { class: "py-1 pr-3 font-mono font-semibold", "{s.symbol}" }
                                        td { class: "py-1 pr-3 text-right font-mono", "{w}" }
                                        td {
                                            class: if thin { "py-1 pr-3 text-right font-mono text-slate-400" } else { "py-1 pr-3 text-right font-mono" },
                                            title: if thin { format!("{} trades: too few to read a share from (under {MIN_TRADES}); left out of the index share", s.trades) } else { String::new() },
                                            "{sh}"
                                            if thin { span { class: "ml-1 font-sans text-[10px] uppercase", "low sample" } }
                                        }
                                        td { class: "py-1 pr-3 text-right font-mono", "{s.blocks} ({s.off_exchange_blocks})" }
                                        td { class: "py-1 pr-3 text-right font-mono", "{notional}" }
                                        td { class: "py-1 pr-3 font-mono", "{largest}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(sym: &str, vol: i64, off: i64) -> PrintStats {
        PrintStats {
            symbol: sym.into(),
            trades: MIN_TRADES,
            volume: Decimal::from(vol),
            off_exchange_trades: 1,
            off_exchange_volume: Decimal::from(off),
            blocks: 0,
            block_notional: Decimal::ZERO,
            off_exchange_blocks: 0,
            largest_blocks: vec![],
        }
    }

    #[test]
    fn a_low_sample_is_left_out_of_the_index_share() {
        let weights: BTreeMap<String, Decimal> = [("NVDA", 60), ("NXPI", 40)]
            .into_iter()
            .map(|(s, w)| (s.to_string(), Decimal::from(w)))
            .collect();
        let mut thin = st("NXPI", 100, 100);
        thin.trades = 4;
        let (sh, cov) = weighted_share(&[st("NVDA", 100, 50), thin.clone()], &weights).unwrap();
        assert_eq!(sh, Decimal::from(50));
        assert_eq!(cov.to_string(), "60.0");
        assert!(low_sample(&thin));
        assert!(weighted_share(&[thin], &weights).is_none());
    }

    #[test]
    fn the_index_share_weights_each_stock_and_says_its_coverage() {
        let weights: BTreeMap<String, Decimal> = [("NVDA", 60), ("AMD", 30), ("INTC", 10)]
            .into_iter()
            .map(|(s, w)| (s.to_string(), Decimal::from(w)))
            .collect();
        // NVDA 50% off-exchange, AMD 20%, INTC no volume yet.
        let stats = [st("NVDA", 100, 50), st("AMD", 100, 20), st("INTC", 0, 0)];
        let (sh, cov) = weighted_share(&stats, &weights).unwrap();
        // (60 x 50 + 30 x 20) / 90 = 40.
        assert_eq!(sh, Decimal::from(40));
        assert_eq!(cov.to_string(), "90.0");
        assert!(weighted_share(&[], &weights).is_none());
    }
}
