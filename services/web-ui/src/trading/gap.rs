//! Pure display logic for overnight-gap visibility (gap #20 part 1), from
//! `GET /risk/overnight-gap/{positions,stats}`.
//!
//! The order gate refuses a bot equity entry whose resulting position would
//! lose more than the daily-loss budget in a tail overnight gap, and fails
//! OPEN when it cannot judge. It prices a limit entry at its limit and a
//! market entry at its own quote's higher side, else the newest stored 1m
//! close (BACKLOG `F-22`, fixed 2026-10-10). A dollar-sized bot buy (DCA) it
//! does not check, by operator choice, and an entry it cannot price it lets
//! through, so nothing here claims a bot could not add. Unknown statistics
//! mean bots are not gap-limited there; an unknown display price does not
//! (the gate reads its own quote).
//! Unknown is never shown as a 0% gap, an unread answer is never shown as
//! within budget, a price too old to stand in for a current one prices no
//! verdict, and an answer is shown only against the ledger quantity it was
//! for.

use std::collections::BTreeMap;

use rust_decimal::Decimal;

use crate::api::{GapPositionRow, GapPositionsView, GapStatsView};
use crate::components::ui::Tone;

/// Money for display, 2dp; the full string goes in a title. Anything that
/// does not parse is shown as it came.
pub fn round_money_2dp(s: &str) -> String {
    Decimal::from_str_exact(s.trim())
        .map(|d| d.round_dp(2).to_string())
        .unwrap_or_else(|_| s.to_string())
}

#[derive(Debug, Clone, PartialEq)]
pub enum GapColumn {
    Loading,
    Unavailable,
    Rows {
        by_id: BTreeMap<String, GapPositionRow>,
        total_worst_case: Option<String>,
        budget: Option<String>,
        excluded: u32,
        /// When the server answered: ages in the answer are as of then.
        as_of_ns: Option<i64>,
        /// The answer's account read failed: the order gate makes the same
        /// read, so no row in this answer may claim the gate still judges.
        account_failed: bool,
    },
}

impl GapColumn {
    pub fn from_result<E>(r: Option<&Result<GapPositionsView, E>>) -> Self {
        match r {
            None => GapColumn::Loading,
            Some(Err(_)) => GapColumn::Unavailable,
            Some(Ok(v)) => GapColumn::Rows {
                by_id: v
                    .positions
                    .iter()
                    .map(|p| (p.instrument_id.clone(), p.clone()))
                    .collect(),
                total_worst_case: v.total_worst_case.clone(),
                budget: v.positions.iter().find_map(|p| p.verdict.budget.clone()),
                excluded: v.rows_excluded_from_total,
                as_of_ns: v.as_of_ns,
                account_failed: v
                    .positions
                    .iter()
                    .any(|p| p.verdict.unknown_reason.as_deref() == Some("account_unavailable")),
            },
        }
    }
}

fn reason_text(reason: Option<&str>, age_secs: Option<i64>) -> String {
    match reason {
        Some("no_row") => "no statistics".into(),
        Some("too_few_samples") => "too few gaps".into(),
        Some("stale") => match age_secs {
            Some(a) => format!("stale {}d", a / 86_400),
            None => "stale".into(),
        },
        Some("no_quote") | Some("no_price") => "no price".into(),
        Some("stale_price") => "price stale".into(),
        Some("account_unavailable") => "account unavailable".into(),
        Some("marketdata_unavailable") => "statistics unavailable".into(),
        Some(other) => other.to_string(),
        None => "unknown".into(),
    }
}

/// The tail the verdict was priced on, as a label and its percentage.
/// The tail the verdict was judged on, as `(name, rounded %, exact %)`. The
/// statistics carry full numeric precision ("2.7259210308937716834627457500"),
/// which overflowed the chip and pushed the row's actions off screen; the
/// label shows 2 dp and the title keeps the exact figure.
fn tail_pct(p: &GapPositionRow) -> Option<(&'static str, String, String)> {
    let row = p.row.as_ref()?;
    let (name, exact) = match p.verdict.tail.as_deref() {
        Some("upside") => ("p99", row.p99_pct.clone()?),
        // A short with no p99 is judged on |p1| (`overnight_gap.rs`), so the
        // label shows the magnitude its name promises.
        Some("downside_stand_in_for_short") => (
            "|p1| (short)",
            Decimal::from_str_exact(row.p1_pct.trim())
                .map(|d| d.abs().to_string())
                .unwrap_or_else(|_| row.p1_pct.clone()),
        ),
        _ => ("p1", row.p1_pct.clone()),
    };
    Some((name, round_money_2dp(&exact), exact))
}

fn qty(s: &str) -> Option<Decimal> {
    Decimal::from_str_exact(s.trim()).ok()
}

/// A duration in seconds, at the largest whole unit that fits.
fn age_text(secs: i64) -> String {
    match secs.max(0) {
        s if s < 120 => format!("{s}s"),
        s if s < 7_200 => format!("{}m", s / 60),
        s if s < 172_800 => format!("{}h", s / 3_600),
        s => format!("{}d", s / 86_400),
    }
}

/// Where the row's price came from, for a title. The age is as of the
/// answer, so it is stamped with when that was.
fn price_line(p: &GapPositionRow, as_of_ns: Option<i64>) -> String {
    let at = as_of_ns
        .map(|t| format!(" at {}", crate::components::ui::format_et(t)))
        .unwrap_or_default();
    match (
        p.price.as_deref(),
        p.price_source.as_deref(),
        p.price_age_secs,
    ) {
        (Some(px), Some("last_1m_bar"), Some(age)) => {
            format!(
                "Priced at {px}, the last stored 1m close ({} old{at}).",
                age_text(age)
            )
        }
        (Some(px), Some("quote"), _) => format!("Priced at {px}, the quote mid."),
        (Some(px), _, _) => format!("Priced at {px}."),
        _ => String::new(),
    }
}

/// The Overnight gap cell: `(tone, label, title)`. `ledger_qty` is the
/// row's own, `None` when the ledger could not be read. An answer is shown
/// only against the exact quantity it was for: another quantity (flat
/// included) is re-checking, and an unreadable ledger cannot be matched.
pub fn gap_cell(
    col: &GapColumn,
    instrument_id: &str,
    ledger_qty: Option<&str>,
) -> (Tone, String, String) {
    let ledger = ledger_qty.and_then(qty);
    let held = ledger.filter(|q| !q.is_zero());
    let (by_id, as_of_ns, account_failed) =
        match col {
            GapColumn::Loading => return (Tone::Neutral, "Checking…".into(), String::new()),
            GapColumn::Unavailable => return (
                Tone::Warn,
                "unavailable".into(),
                "The overnight-gap check could not be read. This is unknown, not within budget."
                    .into(),
            ),
            GapColumn::Rows {
                by_id,
                as_of_ns,
                account_failed,
                ..
            } => (by_id, *as_of_ns, *account_failed),
        };
    let Some(p) = by_id.get(instrument_id) else {
        if ledger.is_none() {
            return (
                Tone::Neutral,
                "—".into(),
                "The ledger could not be read.".into(),
            );
        }
        return match held {
            Some(_) => (
                Tone::Warn,
                "Not yet checked".into(),
                "This position was not in the last overnight-gap check.".into(),
            ),
            None => (
                Tone::Neutral,
                "—".into(),
                "Not in the platform's ledger".into(),
            ),
        };
    };
    let Some(ledger) = ledger else {
        return (
            Tone::Warn,
            "ledger unavailable".into(),
            format!(
                "The ledger could not be read, so this answer (for {}) cannot be matched to the position. Not shown as a verdict.",
                p.net_qty
            ),
        );
    };
    // Only an exact match licenses a verdict: a ledger that went flat is not
    // the position this answer was for, and a re-read is on its way.
    if qty(&p.net_qty) != Some(ledger) {
        return (
            Tone::Warn,
            "Re-checking…".into(),
            "The ledger and the last overnight-gap check disagree; re-checking.".into(),
        );
    }
    let v = &p.verdict;
    let worst = v.worst_case.as_deref().unwrap_or("?");
    let budget = v.budget.as_deref().unwrap_or("?");
    let title_money = format!(
        "Worst case {worst} against a {budget} daily-loss budget (account-wide). {}",
        price_line(p, as_of_ns)
    );
    let title_money = title_money.trim_end();
    match v.verdict.as_str() {
        "breach" => {
            let (tail, pct, exact) = tail_pct(p).unwrap_or(("tail", "?".into(), "?".into()));
            (
                Tone::Warn,
                format!(
                    "{tail} {pct}% · {} > {}",
                    round_money_2dp(worst),
                    round_money_2dp(budget)
                ),
                format!(
                    "Over budget: {title_money} Tail {tail} {exact}%. The order gate refuses a bot entry whose resulting position is over budget, priced at its limit or the current quote; a dollar-sized bot buy is not gap-checked, and an entry the gate cannot price is let through."
                ),
            )
        }
        "within_budget" => {
            let (tail, pct, exact) = tail_pct(p).unwrap_or(("tail", "?".into(), "?".into()));
            (
                Tone::Neutral,
                format!(
                    "{pct}% · {} of {}",
                    round_money_2dp(worst),
                    round_money_2dp(budget)
                ),
                format!("Within budget: {title_money} Tail {tail} {exact}%."),
            )
        }
        "not_applicable" => (
            Tone::Neutral,
            "n/a (crypto)".into(),
            "Trades continuously: no overnight gap.".into(),
        ),
        _ => (
            Tone::Warn,
            format!(
                "Unknown · {}",
                reason_text(
                    v.unknown_reason
                        .as_deref()
                        .or(p.stat.unknown_reason.as_deref()),
                    p.row.as_ref().map(|r| r.age_secs)
                )
            ),
            {
                let line = price_line(p, as_of_ns);
                let reason = v
                    .unknown_reason
                    .as_deref()
                    .or(p.stat.unknown_reason.as_deref());
                // What the gate can do depends on why this display could not
                // judge: a missing display price says nothing about a bot
                // entry (the gate prices a limit at its limit and a market
                // entry from its own quote, `F-22`); a failed
                // account read fails the gate's own identical read; a failed
                // statistics read here says nothing either way; statistics
                // the gate classifies the same way leave it unable to judge.
                let gate = match (reason, p.stat.status.as_str()) {
                    // The same answer's account read failed, and the gate
                    // makes that read for every entry, limit ones included.
                    (Some("stale_price" | "no_price" | "no_quote"), "known") if account_failed => {
                        "This display could not price it, and the account could not be read for this check. The order gate makes the same account read, so while it fails a bot entry here is not judged either."
                    }
                    (Some("stale_price" | "no_price" | "no_quote"), "known") => {
                        "This display could not judge it. The order gate still judges a bot entry here: a limit at its limit price, a market entry at the gate's own quote or a recent bar. A dollar-sized bot buy, or an entry nothing prices, is let through."
                    }
                    (Some("account_unavailable"), _) => {
                        "The account could not be read. The order gate needs the same read, and lets bot entries through unjudged while it fails."
                    }
                    (Some("marketdata_unavailable"), _) => {
                        "The statistics could not be read here; whether the order gate can judge this is unknown."
                    }
                    _ => "Not judged: a bot's entry here is not gap-limited.",
                };
                let why = match v.unknown_reason.as_deref() {
                    Some("stale_price") => format!(
                        " {line} That price has missed regular trading since, so it prices no verdict. A stalled equity feed or a market holiday."
                    ),
                    _ if line.is_empty() => String::new(),
                    _ => format!(" {line}"),
                };
                format!("{gate}{why}")
            },
        ),
    }
}

/// Non-zero held quantities by instrument, normalised so `"10"` and
/// `"10.000"` agree. The trading screen re-reads the gap route only when the
/// ledger's set differs from the one the answer was for: each read can cost
/// a paced account call on the order path's budget, so never per order event.
pub fn held_quantities<'a>(
    rows: impl Iterator<Item = (&'a str, &'a str)>,
) -> BTreeMap<String, Decimal> {
    rows.filter_map(|(id, q)| {
        qty(q)
            .filter(|d| !d.is_zero())
            .map(|d| (id.to_string(), d.normalize()))
    })
    .collect()
}

/// The line under the panel: the sum is context, never a verdict, and only
/// for the positions the ledger holds now. `ledger` is the ledger's held
/// quantities, `None` when it could not be read.
pub fn total_note(col: &GapColumn, ledger: Option<&BTreeMap<String, Decimal>>) -> Option<String> {
    let GapColumn::Rows {
        by_id,
        total_worst_case: Some(total),
        budget,
        excluded,
        ..
    } = col
    else {
        return None;
    };
    let Some(ledger) = ledger else {
        return Some("Total not shown: the ledger could not be read.".into());
    };
    let answered = held_quantities(
        by_id
            .values()
            .map(|p| (p.instrument_id.as_str(), p.net_qty.as_str())),
    );
    if &answered != ledger {
        return Some(
            "Total not shown: the ledger and the last overnight-gap check disagree; re-checking."
                .into(),
        );
    }
    let mut out = format!(
        "If every position gapped at its tail together: {}",
        round_money_2dp(total)
    );
    if let Some(b) = budget {
        out.push_str(&format!(
            " against a {} daily-loss budget",
            round_money_2dp(b)
        ));
    }
    out.push_str(" (account-wide; context, not a verdict).");
    if *excluded > 0 {
        out.push_str(&format!(" {excluded} position(s) could not be priced."));
    }
    Some(out)
}

/// The strip above the panel. `None` when the statistics database is not
/// connected: the risk-degraded banner already says so.
pub fn stats_strip(v: &GapStatsView) -> Option<(Tone, String)> {
    if v.marketdata != "connected" {
        return None;
    }
    let total = v.instruments.len();
    let s = &v.summary;
    let oldest = s
        .oldest_age_secs
        .map(|a| format!(" (oldest {}d)", a / 86_400))
        .unwrap_or_default();
    // Statistics alone do not mean the gate limits every bot order: a
    // dollar-sized buy is not checked (operator choice), and an entry the
    // gate cannot price is let through. Hence amber even when all are usable.
    const GATE: &str = " Where they are usable, the order gate refuses a bot's equity entry over the gap budget; a dollar-sized bot buy (DCA) is not gap-checked, and an entry the gate cannot price is let through.";
    if s.known as usize == total {
        return Some((
            Tone::Warn,
            format!("Gap statistics usable for all {total} equities{oldest}.{GATE}"),
        ));
    }
    Some((
        Tone::Warn,
        format!(
            "Gap statistics usable for {} of {total} equities; {} stale, {} with too few gaps, {} with none{oldest}.{GATE}",
            s.known, s.stale, s.too_few_samples, s.no_row
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{
        GapRowView, GapStatView, GapStatsInstrument, GapStatsSummary, GapVerdictView,
    };

    /// Seen on the paper host 2026-10-09: an AAPL short's chip read
    /// "2.7259210308937716834627457500% · …", wide enough to push the row's
    /// Close off screen. The label rounds; the title keeps the exact tail.
    #[test]
    fn the_tail_percentage_is_rounded_in_the_label_and_exact_in_the_title() {
        let mut p = pos("within_budget", None, Some("downside_stand_in_for_short"));
        p.row.as_mut().unwrap().p1_pct = "-2.7259210308937716834627457500".into();
        let (_, label, title) = gap_cell(&col(p.clone()), "SOXL.US", Some("10"));
        assert!(label.starts_with("2.73% · "), "{label}");
        assert!(!label.contains("2.7259"), "{label}");
        assert!(
            title.contains("Tail |p1| (short) 2.7259210308937716834627457500%."),
            "{title}"
        );
        p.verdict.verdict = "breach".into();
        let (_, label, _) = gap_cell(&col(p), "SOXL.US", Some("10"));
        assert!(label.starts_with("|p1| (short) 2.73% · "), "{label}");
    }

    fn pos(verdict: &str, reason: Option<&str>, tail: Option<&str>) -> GapPositionRow {
        GapPositionRow {
            instrument_id: "SOXL.US".into(),
            net_qty: "10".into(),
            price: Some("106".into()),
            price_source: Some("last_1m_bar".into()),
            price_age_secs: Some(300),
            stat: GapStatView {
                status: if verdict == "unknown" {
                    "unknown"
                } else {
                    "known"
                }
                .into(),
                unknown_reason: reason.map(str::to_string),
            },
            row: Some(GapRowView {
                p1_pct: "-13.51".into(),
                p5_pct: "-6".into(),
                p50_pct: "0.1".into(),
                p99_pct: Some("11.2".into()),
                sample_count: 500,
                age_secs: 41 * 86_400,
            }),
            verdict: GapVerdictView {
                verdict: verdict.into(),
                worst_case: (verdict == "breach" || verdict == "within_budget").then(|| {
                    if verdict == "breach" {
                        "2107.123".into()
                    } else {
                        "153.06".into()
                    }
                }),
                budget: Some("1610.70".into()),
                tail: tail.map(str::to_string),
                unknown_reason: reason.map(str::to_string),
            },
        }
    }

    fn col(p: GapPositionRow) -> GapColumn {
        GapColumn::from_result::<()>(Some(&Ok(GapPositionsView {
            kill_pct: "5".into(),
            equity: Some("32214".into()),
            positions: vec![p],
            total_worst_case: Some("153.06".into()),
            rows_excluded_from_total: 1,
            as_of_ns: None,
        })))
    }

    fn gap_cell_t(c: &GapColumn, id: &str) -> (Tone, String, String) {
        gap_cell(c, id, Some("10"))
    }

    #[test]
    fn an_answer_for_another_quantity_never_shows_a_verdict() {
        let c = col(pos("within_budget", None, Some("downside")));
        let (t, l, _) = gap_cell(&c, "SOXL.US", Some("120"));
        assert_eq!((t, l.as_str()), (Tone::Warn, "Re-checking…"));
        let (t, l, _) = gap_cell(&c, "AAPL.US", Some("5"));
        assert_eq!((t, l.as_str()), (Tone::Warn, "Not yet checked"));
        assert_eq!(gap_cell(&c, "AAPL.US", None).1, "—");
    }

    #[test]
    fn each_verdict_reads_as_itself() {
        let (t, l, title) = gap_cell_t(&col(pos("breach", None, Some("downside"))), "SOXL.US");
        assert_eq!(t, Tone::Warn);
        assert_eq!(l, "p1 -13.51% · 2107.12 > 1610.70");
        assert!(
            title.contains("2107.123"),
            "full value in the title: {title}"
        );
        let (t, l, _) = gap_cell_t(
            &col(pos("within_budget", None, Some("downside"))),
            "SOXL.US",
        );
        assert_eq!(
            (t, l.as_str()),
            (Tone::Neutral, "-13.51% · 153.06 of 1610.70")
        );
        let (_, l, _) = gap_cell_t(&col(pos("breach", None, Some("upside"))), "SOXL.US");
        assert!(l.starts_with("p99 11.2%"), "{l}");
        let (t, l, _) = gap_cell_t(&col(pos("unknown", Some("stale"), None)), "SOXL.US");
        assert_eq!((t, l.as_str()), (Tone::Warn, "Unknown · stale 41d"));
        let (_, l, _) = gap_cell_t(&col(pos("not_applicable", None, None)), "SOXL.US");
        assert_eq!(l, "n/a (crypto)");
        assert_eq!(
            gap_cell(&col(pos("breach", None, None)), "AAPL.US", None).1,
            "—"
        );
    }

    #[test]
    fn a_flat_or_unreadable_ledger_never_shows_another_quantitys_verdict() {
        let c = col(pos("within_budget", None, Some("downside")));
        let (t, l, _) = gap_cell(&c, "SOXL.US", Some("0"));
        assert_eq!((t, l.as_str()), (Tone::Warn, "Re-checking…"));
        // An unreadable ledger is not "the position changed": it is unknown.
        for ledger in [Some("ten"), None] {
            let (t, l, title) = gap_cell(&c, "SOXL.US", ledger);
            assert_eq!(
                (t, l.as_str()),
                (Tone::Warn, "ledger unavailable"),
                "{ledger:?}"
            );
            assert!(title.contains("for 10"), "{title}");
        }
        assert_eq!(gap_cell(&c, "AAPL.US", None).1, "—");
    }

    #[test]
    fn held_quantities_ignore_scale_and_flat_rows() {
        let a = held_quantities([("SOXL.US", "10"), ("AAPL.US", "0")].into_iter());
        let b = held_quantities([("SOXL.US", "10.000")].into_iter());
        assert_eq!(a, b);
        assert_ne!(a, held_quantities([("SOXL.US", "9")].into_iter()));
    }

    /// A dollar-sized bot buy is not gap-checked (operator, 2026-10-10) and an
    /// entry the gate cannot price is let through, so the breach cell never
    /// says a bot could not add. Since `F-22` it no longer says a market
    /// entry is unlimited.
    #[test]
    fn a_breach_never_claims_a_bot_could_not_add() {
        let (_, _, title) = gap_cell_t(&col(pos("breach", None, Some("downside"))), "SOXL.US");
        assert!(!title.contains("could not add"), "{title}");
        assert!(
            title.contains("a dollar-sized bot buy is not gap-checked"),
            "{title}"
        );
        assert!(title.contains("the current quote"), "{title}");
        assert!(!title.contains("not gap-limited"), "{title}");
    }

    #[test]
    fn the_title_says_where_the_price_came_from_and_a_stale_one_prices_nothing() {
        let (_, _, title) = gap_cell_t(
            &col(pos("within_budget", None, Some("downside"))),
            "SOXL.US",
        );
        assert!(
            title.contains("Priced at 106, the last stored 1m close (5m old)."),
            "{title}"
        );
        let mut p = pos("unknown", Some("stale_price"), None);
        p.stat.status = "known".into();
        p.stat.unknown_reason = None;
        p.price_age_secs = Some(5 * 86_400);
        let (t, l, title) = gap_cell_t(&col(p.clone()), "SOXL.US");
        assert_eq!((t, l.as_str()), (Tone::Warn, "Unknown · price stale"));
        assert!(title.contains("(5d old)"), "{title}");
        assert!(title.contains("prices no verdict"), "{title}");
        // Known statistics: the gate still judges a bot entry, a market one
        // from its own quote (`F-22`).
        assert!(title.contains("still judges a bot entry here"), "{title}");
        assert!(
            title.contains("a market entry at the gate's own quote"),
            "{title}"
        );
        assert!(!title.contains("not gap-limited"), "{title}");
        assert!(!title.contains("Not judged: a bot's entry"), "{title}");
        // The age is stamped with when the answer was given.
        let GapColumn::Rows {
            by_id,
            total_worst_case,
            budget,
            excluded,
            ..
        } = col(p)
        else {
            unreachable!()
        };
        let at = GapColumn::Rows {
            by_id,
            total_worst_case,
            budget,
            excluded,
            as_of_ns: Some(1_791_301_267_000_000_000),
            account_failed: false,
        };
        let (_, _, title) = gap_cell_t(&at, "SOXL.US");
        assert!(title.contains("(5d old at "), "{title}");
    }

    /// A failed read is never a definite claim about the gate: a failed
    /// account read fails the gate's own read too, and a failed statistics
    /// read here says nothing about the gate's.
    #[test]
    fn a_failed_read_names_what_it_means_for_the_gate() {
        let mut p = pos("unknown", Some("account_unavailable"), None);
        p.stat.status = "known".into();
        p.stat.unknown_reason = None;
        let (_, l, title) = gap_cell_t(&col(p), "SOXL.US");
        assert_eq!(l, "Unknown · account unavailable");
        assert!(
            title.contains("lets bot entries through unjudged"),
            "{title}"
        );
        assert!(!title.contains("still judges"), "{title}");
        let (_, _, title) = gap_cell_t(
            &col(pos("unknown", Some("marketdata_unavailable"), None)),
            "SOXL.US",
        );
        assert!(title.contains("is unknown"), "{title}");
        assert!(!title.contains("not gap-limited"), "{title}");
    }

    /// A no-price row in an answer whose account read failed never claims
    /// the gate still judges: the gate's own account read fails too.
    #[test]
    fn a_no_price_row_beside_a_failed_account_read_claims_nothing_for_the_gate() {
        let mut unpriced = pos("unknown", Some("no_price"), None);
        unpriced.instrument_id = "AAPL.US".into();
        unpriced.stat.status = "known".into();
        unpriced.stat.unknown_reason = None;
        let mut priced = pos("unknown", Some("account_unavailable"), None);
        priced.stat.status = "known".into();
        priced.stat.unknown_reason = None;
        let c = GapColumn::from_result::<()>(Some(&Ok(GapPositionsView {
            kill_pct: "5".into(),
            equity: None,
            positions: vec![unpriced, priced],
            total_worst_case: None,
            rows_excluded_from_total: 2,
            as_of_ns: None,
        })));
        let (_, _, title) = gap_cell(&c, "AAPL.US", Some("10"));
        assert!(!title.contains("still judges"), "{title}");
        assert!(title.contains("not judged either"), "{title}");
    }

    /// Unknown statistics leave the gate unable to judge any bot entry.
    #[test]
    fn unknown_statistics_say_bots_are_not_gap_limited() {
        let (_, _, title) = gap_cell_t(&col(pos("unknown", Some("no_row"), None)), "SOXL.US");
        assert!(
            title.starts_with("Not judged: a bot's entry here is not gap-limited."),
            "{title}"
        );
    }

    #[test]
    fn an_unread_answer_is_never_within_budget() {
        let (t, l, _) = gap_cell_t(&GapColumn::Unavailable, "SOXL.US");
        assert_eq!((t, l.as_str()), (Tone::Warn, "unavailable"));
        assert!(!gap_cell_t(&GapColumn::Loading, "SOXL.US").1.contains("of"));
        let (_, l, _) = gap_cell_t(&col(pos("unknown", Some("no_quote"), None)), "SOXL.US");
        assert!(!l.contains('%'), "unknown is never a percentage: {l}");
    }

    #[test]
    fn the_total_is_context_and_names_what_it_left_out() {
        let c = col(pos("within_budget", None, Some("downside")));
        let held = held_quantities([("SOXL.US", "10")].into_iter());
        let note = total_note(&c, Some(&held)).unwrap();
        assert!(note.contains("153.06 against a 1610.70"), "{note}");
        assert!(note.contains("not a verdict"), "{note}");
        assert!(note.contains("1 position(s) could not be priced"), "{note}");
        assert_eq!(total_note(&GapColumn::Unavailable, Some(&held)), None);
    }

    /// A total for other quantities, or against an unread ledger, is never
    /// shown as the account's.
    #[test]
    fn the_total_is_withheld_while_the_ledger_disagrees() {
        let c = col(pos("within_budget", None, Some("downside")));
        let moved = held_quantities([("SOXL.US", "20")].into_iter());
        let note = total_note(&c, Some(&moved)).unwrap();
        assert!(note.starts_with("Total not shown"), "{note}");
        assert!(!note.contains("153.06"), "{note}");
        let note = total_note(&c, None).unwrap();
        assert!(note.contains("ledger could not be read"), "{note}");
    }

    fn stats(known: u32, total: usize, marketdata: &str) -> GapStatsView {
        GapStatsView {
            marketdata: marketdata.into(),
            min_samples: 100,
            max_age_secs: 2_592_000,
            instruments: (0..total)
                .map(|i| GapStatsInstrument {
                    instrument_id: format!("I{i}.US"),
                    stat: GapStatView {
                        status: "known".into(),
                        unknown_reason: None,
                    },
                    row: None,
                })
                .collect(),
            summary: GapStatsSummary {
                known,
                no_row: total as u32 - known,
                too_few_samples: 0,
                stale: 0,
                oldest_age_secs: Some(3 * 86_400),
            },
        }
    }

    #[test]
    fn the_strip_says_what_is_not_gap_limited() {
        let (t, s) = stats_strip(&stats(1, 3, "connected")).unwrap();
        assert_eq!(t, Tone::Warn);
        assert!(s.contains("usable for 1 of 3 equities"), "{s}");
        // Never reads as full gate coverage: a dollar-sized bot buy is not
        // checked, and an entry the gate cannot price is let through.
        let (t, s) = stats_strip(&stats(3, 3, "connected")).unwrap();
        assert_eq!(t, Tone::Warn);
        assert!(s.contains("all 3") && s.contains("not gap-checked"), "{s}");
        assert!(!s.contains("checkable"), "{s}");
        // Since `F-22` the gate prices a market entry.
        assert!(
            !s.contains("cannot price a bot's equity market entry"),
            "{s}"
        );
        assert_eq!(stats_strip(&stats(0, 0, "unavailable")), None);
    }

    /// The exact body core-api's positions route answers.
    #[test]
    fn the_views_decode() {
        let v: GapPositionsView = serde_json::from_str(
            r#"{"account_wide":true,"kill_pct":"5","equity":"32333.48","positions":[
                {"instrument_id":"SOXL.US","net_qty":"10","price":null,
                 "stat":{"status":"known","unknown_reason":null},
                 "row":{"p1_pct":"-14.44","p5_pct":"-6.1","p50_pct":"0.2","p99_pct":"11.2",
                        "sample_count":500,"window_start_ns":1,"window_end_ns":2,"age_secs":86400},
                 "verdict":{"verdict":"unknown","worst_case":null,"budget":null,"tail":null,
                            "unknown_reason":"no_quote"}}],
               "total_worst_case":null,"rows_excluded_from_total":1}"#,
        )
        .unwrap();
        assert_eq!(
            v.positions[0].verdict.unknown_reason.as_deref(),
            Some("no_quote")
        );
        let s: GapStatsView = serde_json::from_str(
            r#"{"marketdata":"unavailable","min_samples":100,"max_age_secs":2592000,"instruments":[],
               "summary":{"known":0,"no_row":0,"too_few_samples":0,"stale":0,"oldest_age_secs":null}}"#,
        )
        .unwrap();
        assert_eq!(s.marketdata, "unavailable");
    }
}
