//! The pre-market scanner screen.
//!
//! Ranks the whole tradable US equity universe by gap between 04:00 and 09:30
//! ET. The server ranks; this screen filters. That split is deliberate — the
//! thresholds an operator wants change by the morning, and keeping them client
//! side means changing one costs a keystroke rather than a redeploy.
//!
//! # Three different empty states, and they must not look alike
//!
//! - **Loading** — the fetch is in flight.
//! - **Failed** — core-api answered `503`; we cannot tell whether anything
//!   gapped. Rendered as an error, alone, never above a table.
//! - **No scan** — core-api answered `200` with `scan: null`. There genuinely
//!   is no current board, which is the normal state for twenty hours a day.
//!
//! Collapsing the second into the third would print "nothing is gapping" over
//! an outage — the shape of the SP3 finding where an empty list *with* errors
//! rendered as a green "Clean sweep".
//!
//! Money is never parsed to `f64` (CLAUDE.md principle 4). Values render as
//! the decimal strings they arrive as; the filters compare `rust_decimal`.

use dioxus::prelude::*;
use rust_decimal::Decimal;
use std::str::FromStr;

use crate::api::{premarket_scan, ScanDocument, ScanRow};

/// How often the board re-fetches, in milliseconds. Matches the scanner
/// service's own 60s cadence — polling faster would re-render the same
/// document, slower would make the screen lag the board it displays.
///
/// Only the `web` build has a timer to use it, but the constant stays
/// unconditional so the cadence is stated once, in one place, whichever target
/// is being read.
#[cfg_attr(not(feature = "web"), allow(dead_code))]
const REFRESH_MS: u32 = 60_000;

/// The operator's thresholds. All optional: an empty box means "no bound",
/// not zero.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filters {
    pub min_gap_abs: Option<Decimal>,
    pub min_vol: Option<u64>,
    pub min_price: Option<Decimal>,
    pub max_price: Option<Decimal>,
}

/// Parse a filter box. Blank or unparseable means "no bound" — a half-typed
/// number must not silently empty the board.
fn bound(raw: &str) -> Option<Decimal> {
    let t = raw.trim();
    if t.is_empty() {
        None
    } else {
        Decimal::from_str(t).ok()
    }
}

fn vol_bound(raw: &str) -> Option<u64> {
    let t = raw.trim();
    if t.is_empty() {
        None
    } else {
        t.parse().ok()
    }
}

/// Whether a row survives the filters.
///
/// A value that will not parse leaves its own filter UNAPPLIED rather than
/// rejecting the row. Hiding a row because we could not read one of its
/// fields would make it invisible with nothing to say so; showing it puts the
/// oddity in front of the operator, which is the legacy "optional upstream
/// data fails open" lesson applied to a view.
pub fn passes(row: &ScanRow, f: &Filters) -> bool {
    if let (Some(min), Some(gap)) = (f.min_gap_abs, Decimal::from_str(&row.gap_pct).ok()) {
        if gap.abs() < min {
            return false;
        }
    }
    if let Some(min) = f.min_vol {
        // An unknown volume is not a small one. A pre-market mover whose
        // volume the vendor has not published yet is exactly the row an
        // operator wants to see.
        if let Some(v) = row.premkt_vol {
            if v < min {
                return false;
            }
        }
    }
    if let Ok(price) = Decimal::from_str(&row.last) {
        if f.min_price.is_some_and(|m| price < m) || f.max_price.is_some_and(|m| price > m) {
            return false;
        }
    }
    true
}

/// Time-of-day of a nanosecond epoch stamp, in UTC.
///
/// Pure integer arithmetic rather than a date library: this renders in WASM,
/// and the value only has to let an operator see at a glance that the board is
/// current. The TTL on the stored document is what actually prevents a stale
/// board being served at all.
pub fn utc_hms(ns: i64) -> String {
    let secs = ns.div_euclid(1_000_000_000);
    let tod = secs.rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02}Z",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

/// A cell whose value the vendor did not supply. Never `0` — an unknown
/// figure and a zero one mean opposite things.
fn cell(v: &Option<String>) -> String {
    v.clone().unwrap_or_else(|| "—".to_string())
}

/// Render the volume ratio as a MULTIPLE of the reference day: `8675×`.
///
/// It arrives as a bare decimal string, and a four-digit one under a
/// "Vol / prev day" header reads like a formatting bug rather than "this has
/// already traded 8,675 times its previous full day's volume". The `×` is what
/// makes it a ratio to the eye.
///
/// Precision narrows as magnitude grows, because the fourth decimal of
/// 8675.4238 is noise while the second decimal of 0.02 is the entire value. A
/// non-zero ratio below 0.01 becomes `<0.01×` rather than rounding to `0.00×`,
/// which would read as "nothing traded" — the same absent-versus-zero
/// distinction the rest of this screen keeps.
///
/// Formatting only. The published value keeps its full precision on the wire;
/// nothing here changes what was measured.
pub fn vol_multiple_cell(v: &Option<String>) -> String {
    let Some(raw) = v else {
        return "—".to_string();
    };
    // An unparseable value is shown verbatim rather than hidden behind a dash:
    // a surprise in the data should reach the operator, not be swallowed.
    let Ok(d) = Decimal::from_str(raw) else {
        return raw.clone();
    };
    if d.is_zero() {
        return "0×".to_string();
    }
    let hundredth = Decimal::new(1, 2);
    let abs = d.abs();
    let body = if abs < hundredth {
        "<0.01".to_string()
    } else if abs < Decimal::ONE {
        d.round_dp(2).to_string()
    } else if abs < Decimal::from(100) {
        d.round_dp(1).normalize().to_string()
    } else {
        d.round_dp(0).to_string()
    };
    format!("{body}×")
}

fn vol_cell(v: Option<u64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "—".to_string())
}

/// A counter that advances every [`REFRESH_MS`], used to restart the fetch.
///
/// Read *inside* the `use_resource` async block so `ReactiveContext` tracks it
/// for the future's whole lifetime — the idiom `screens::factory` already uses
/// for its tab signal.
///
/// Web-only: `gloo_timers` sits behind the `web` feature because the server
/// build has no browser timer, and SSR renders one frame and stops, so there
/// is nothing for a server-side interval to refresh.
fn use_refresh_tick() -> Signal<u32> {
    #[allow(unused_mut)]
    let mut tick = use_signal(|| 0u32);
    #[cfg(feature = "web")]
    use_future(move || async move {
        loop {
            gloo_timers::future::TimeoutFuture::new(REFRESH_MS).await;
            tick.set(tick() + 1);
        }
    });
    tick
}

/// Whether `ts_ns` falls in the scanner's publishing window: a weekday,
/// 04:00 to 09:30 ET. Holidays are not known here; the warning says so.
pub fn scanner_should_be_publishing(ts_ns: i64) -> bool {
    let (weekday, minutes) = crate::components::ui::eastern_weekday_minutes(ts_ns);
    (1..=5).contains(&weekday) && (4 * 60..9 * 60 + 30).contains(&minutes)
}

#[component]
pub fn Scanner() -> Element {
    // `use_resource`, never `use_server_future`: this sits behind
    // `RequireAuth` + `NavHeader`, and a third suspense point on top of theirs
    // hits the Dioxus 0.7.9 fullstack hydration bug documented on
    // `crate::auth::RequireAuth`, which leaves the page permanently dead.
    let tick = use_refresh_tick();
    let scan = use_resource(move || async move {
        let _ = tick();
        premarket_scan().await
    });

    let mut min_gap = use_signal(String::new);
    let mut min_vol = use_signal(String::new);
    let mut min_price = use_signal(String::new);
    let mut max_price = use_signal(String::new);

    let filters = Filters {
        min_gap_abs: bound(&min_gap()),
        min_vol: vol_bound(&min_vol()),
        min_price: bound(&min_price()),
        max_price: bound(&max_price()),
    };

    rsx! {
        div { class: "min-w-0",
            div { class: "mx-auto max-w-6xl p-6",
                h1 { class: "mb-1 text-2xl font-bold tracking-tight text-slate-900", "Pre-market scanner" }
                p { class: "mb-4 text-sm text-slate-500",
                    "Every tradable US equity, ranked by the size of its move against the previous close. Scans 04:00–09:30 ET on session days."
                }

                div { class: "mb-4 flex flex-wrap items-end gap-3 rounded-xl border border-slate-200 bg-white p-4",
                    FilterBox {
                        label: "Min |gap| %",
                        value: min_gap(),
                        oninput: move |v| min_gap.set(v),
                    }
                    FilterBox {
                        label: "Min volume",
                        value: min_vol(),
                        oninput: move |v| min_vol.set(v),
                    }
                    FilterBox {
                        label: "Min price",
                        value: min_price(),
                        oninput: move |v| min_price.set(v),
                    }
                    FilterBox {
                        label: "Max price",
                        value: max_price(),
                        oninput: move |v| max_price.set(v),
                    }
                    span { class: "text-xs text-slate-400", "Blank means no bound." }
                }

                match scan() {
                    None => rsx! {
                        div { class: "text-sm text-slate-500", "Loading scan…" }
                    },
                    // core-api could not read the board. NOT "nothing gapped".
                    Some(Err(_)) => rsx! {
                        div { class: "rounded-md bg-red-50 p-4 text-sm text-red-700",
                            "Could not load the scan. The scanner cache is unreachable, so it is unknown whether anything is gapping."
                        }
                    },
                    Some(Ok(resp)) => match resp.scan {
                        None => rsx! {
                            if scanner_should_be_publishing(crate::components::ui::now_ns()) {
                                // Gap #66: a dead or disabled scanner used to read
                                // exactly like "before 04:00".
                                div { class: "rounded-md border border-amber-300 bg-amber-50 p-4 text-sm text-amber-900", role: "status",
                                    "No scan, but the scanner should be publishing now (04:00–09:30 ET on weekdays). \
                                     It may be disabled or stopped on this host. On a market holiday this is expected."
                                }
                            } else {
                                div { class: "rounded-md bg-slate-100 p-4 text-sm text-slate-600",
                                    "No current scan. The scanner publishes between 04:00 and 09:30 ET on session days."
                                }
                            }
                        },
                        Some(doc) => rsx! {
                            ScanBoard { doc, filters }
                        },
                    },
                }
            }
        }
    }
}

#[component]
fn FilterBox(label: String, value: String, oninput: EventHandler<String>) -> Element {
    rsx! {
        label { class: "flex flex-col text-xs font-medium text-slate-500",
            "{label}"
            input {
                r#type: "text",
                class: "mt-1 w-28 rounded border border-slate-300 px-2 py-1 text-sm text-slate-800",
                value: "{value}",
                oninput: move |e| oninput.call(e.value()),
            }
        }
    }
}

#[component]
fn ScanBoard(doc: ScanDocument, filters: Filters) -> Element {
    let shown: Vec<&ScanRow> = doc.rows.iter().filter(|r| passes(r, &filters)).collect();
    let generated = utc_hms(doc.generated_at_ns);

    rsx! {
        // The board's own provenance. `full_tape: false` means it was built
        // from IEX, which carries a small fraction of pre-market volume — the
        // ranking is then noise, and saying so beats letting someone trade on
        // it.
        if !doc.full_tape {
            div { class: "mb-3 rounded-md bg-amber-50 p-3 text-sm text-amber-800",
                "This board was built from the "
                span { class: "font-mono font-semibold", "{doc.feed}" }
                " feed, which carries only a fraction of pre-market volume. Set ALPACA_DATA_FEED=sip for a ranking that reflects the market."
            }
        }

        div { class: "mb-2 flex flex-wrap gap-4 text-xs text-slate-500",
            span { "Generated " span { class: "font-mono", "{generated}" } }
            span { "Feed " span { class: "font-mono", "{doc.feed}" } }
            span { "Scanned {doc.scanned}" }
            span { "Ranked {doc.ranked}" }
            // Published so "nothing gapped" and "we could not tell" stay
            // distinguishable for the board as a whole, not just per row.
            span { "Unrankable {doc.unrankable}" }
            // Left out before the scan, by choice: a warrant or unit tops a
            // gap board without being a move anyone can act on (#225).
            span { title: "Warrants, units and rights are not scanned",
                "Excluded {doc.dropped_non_equity} warrants, units, rights"
            }
            span { class: "font-medium text-slate-600", "Showing {shown.len()}" }
        }

        if shown.is_empty() {
            div { class: "rounded-md bg-slate-100 p-4 text-sm text-slate-600",
                "No rows match these filters."
            }
        } else {
            div { class: "overflow-x-auto rounded-xl border border-slate-200 bg-white",
                table { class: "min-w-full divide-y divide-slate-200 text-left text-sm",
                    thead { class: "bg-slate-100 text-xs font-semibold uppercase text-slate-500",
                        tr {
                            th { class: "px-4 py-2", "Symbol" }
                            th { class: "px-4 py-2", "Last" }
                            th { class: "px-4 py-2", "Prev close" }
                            th { class: "px-4 py-2", "Gap %" }
                            th { class: "px-4 py-2", "Session vol" }
                            th { class: "px-4 py-2", "Vol / prev day" }
                            th { class: "px-4 py-2", "Spread %" }
                        }
                    }
                    tbody { class: "divide-y divide-slate-100",
                        for row in shown.iter() {
                            {
                                let vol = vol_cell(row.premkt_vol);
                                let frac = vol_multiple_cell(&row.vol_frac_prev_day);
                                let spread = cell(&row.spread_pct);
                                let up = !row.gap_pct.starts_with('-');
                                let gap_class = if up {
                                    "px-4 py-2 font-mono font-semibold text-emerald-700"
                                } else {
                                    "px-4 py-2 font-mono font-semibold text-red-700"
                                };
                                rsx! {
                                    tr { key: "{row.symbol}",
                                        td { class: "px-4 py-2 font-semibold text-slate-800", "{row.symbol}" }
                                        td { class: "px-4 py-2 font-mono", "{row.last}" }
                                        td { class: "px-4 py-2 font-mono", "{row.prev_close}" }
                                        td { class: gap_class, "{row.gap_pct}" }
                                        td { class: "px-4 py-2 font-mono", "{vol}" }
                                        td { class: "px-4 py-2 font-mono", "{frac}" }
                                        td { class: "px-4 py-2 font-mono", "{spread}" }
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

    #[test]
    fn the_scanner_window_is_weekday_pre_market_eastern() {
        // Tue 2026-10-06 08:00 ET = 12:00 UTC.
        assert!(scanner_should_be_publishing(1_791_288_000_000_000_000));
        // Same day 11:41 ET: after the window.
        assert!(!scanner_should_be_publishing(1_791_301_267_000_000_000));
        // Sat 2026-10-03 08:00 ET.
        assert!(!scanner_should_be_publishing(1_791_028_800_000_000_000));
    }

    fn row(symbol: &str, gap: &str, last: &str, vol: Option<u64>) -> ScanRow {
        ScanRow {
            symbol: symbol.to_string(),
            last: last.to_string(),
            prev_close: "100".to_string(),
            gap_pct: gap.to_string(),
            premkt_vol: vol,
            vol_frac_prev_day: None,
            spread_pct: None,
            reference: "prev_daily".to_string(),
        }
    }

    fn gap_at_least(v: &str) -> Filters {
        Filters {
            min_gap_abs: Some(Decimal::from_str(v).unwrap()),
            ..Default::default()
        }
    }

    /// A board published before #225 has no exclusion count. It must still
    /// render, reading zero, rather than fail to decode.
    #[test]
    fn a_board_from_before_the_exclusion_count_still_decodes() {
        let before = r#"{"generated_at_ns":1,"feed":"sip","full_tape":true,"scanned":13104,"ranked":0,"unrankable":41,"rows":[]}"#;
        let after = r#"{"generated_at_ns":1,"feed":"sip","full_tape":true,"scanned":12300,"ranked":0,"unrankable":41,"dropped_non_equity":905,"rows":[]}"#;

        let before: ScanDocument = serde_json::from_str(before).unwrap();
        let after: ScanDocument = serde_json::from_str(after).unwrap();

        assert_eq!(before.dropped_non_equity, 0);
        assert_eq!(after.dropped_non_equity, 905);
    }

    #[test]
    fn no_filters_keeps_every_row() {
        let r = row("A", "1", "5", Some(10));

        assert!(passes(&r, &Filters::default()));
    }

    /// The filter is on the SIZE of the move: a -30% gap is as interesting as
    /// a +30% one, and a min-gap box must not quietly hide every loser.
    #[test]
    fn the_gap_filter_is_on_magnitude_so_losers_survive_it() {
        assert!(passes(&row("DOWN", "-30", "5", None), &gap_at_least("10")));
        assert!(passes(&row("UP", "30", "5", None), &gap_at_least("10")));
        assert!(!passes(&row("FLAT", "-2", "5", None), &gap_at_least("10")));
    }

    #[test]
    fn the_price_range_bounds_both_ends() {
        let f = Filters {
            min_price: Some(Decimal::from_str("1").unwrap()),
            max_price: Some(Decimal::from_str("20").unwrap()),
            ..Default::default()
        };

        assert!(passes(&row("OK", "50", "4.12", None), &f));
        assert!(!passes(&row("PENNY", "900", "0.008", None), &f));
        assert!(!passes(&row("PRICEY", "50", "310.22", None), &f));
    }

    #[test]
    fn the_volume_filter_excludes_thin_rows() {
        let f = Filters {
            min_vol: Some(50_000),
            ..Default::default()
        };

        assert!(passes(&row("BUSY", "10", "5", Some(2_000_000)), &f));
        assert!(!passes(&row("THIN", "10", "5", Some(100)), &f));
    }

    /// An unknown volume is not a small one. A mover whose volume the vendor
    /// has not published yet is exactly the row worth seeing.
    #[test]
    fn an_unknown_volume_is_not_treated_as_below_the_threshold() {
        let f = Filters {
            min_vol: Some(50_000),
            ..Default::default()
        };

        assert!(passes(&row("UNKNOWN", "10", "5", None), &f));
    }

    /// Hiding a row because one of its fields would not parse makes it
    /// invisible with nothing to say so.
    #[test]
    fn an_unparseable_value_leaves_its_own_filter_unapplied() {
        let r = row("WEIRD", "not-a-number", "also-not", Some(1));

        assert!(passes(&r, &gap_at_least("10")));
    }

    /// A half-typed number must not empty the board.
    #[test]
    fn a_blank_or_partial_filter_box_means_no_bound() {
        assert_eq!(bound(""), None);
        assert_eq!(bound("   "), None);
        assert_eq!(bound("-"), None);
        assert_eq!(bound("10"), Some(Decimal::from_str("10").unwrap()));
        assert_eq!(vol_bound(""), None);
        assert_eq!(vol_bound("abc"), None);
        assert_eq!(vol_bound("50000"), Some(50_000));
    }

    #[test]
    fn absent_cells_render_as_a_dash_never_zero() {
        assert_eq!(cell(&None), "—");
        assert_eq!(vol_cell(None), "—");
        assert_eq!(vol_cell(Some(0)), "0", "a real zero is not an absent value");
    }

    /// The reported case: `8675.4238` under a "Vol / prev day" header read as a
    /// formatting bug rather than a ratio.
    #[test]
    fn a_large_ratio_renders_as_a_whole_multiple() {
        assert_eq!(vol_multiple_cell(&Some("8675.4238".into())), "8675×");
        assert_eq!(vol_multiple_cell(&Some("904.2887".into())), "904×");
    }

    /// Precision narrows as magnitude grows: the fourth decimal of 8675 is
    /// noise, the second decimal of 0.02 is the whole value.
    #[test]
    fn precision_follows_magnitude() {
        assert_eq!(vol_multiple_cell(&Some("28.7687".into())), "28.8×");
        assert_eq!(vol_multiple_cell(&Some("4.3207".into())), "4.3×");
        assert_eq!(vol_multiple_cell(&Some("0.3614".into())), "0.36×");
    }

    /// Rounding a real, tiny ratio to `0.00×` would read as "nothing traded",
    /// which is a different claim from "very little did".
    #[test]
    fn a_tiny_but_real_ratio_is_not_rounded_away_to_zero() {
        assert_eq!(vol_multiple_cell(&Some("0.0062".into())), "<0.01×");
        assert_eq!(vol_multiple_cell(&Some("0".into())), "0×");
    }

    #[test]
    fn an_absent_ratio_stays_a_dash_not_a_zero_multiple() {
        assert_eq!(vol_multiple_cell(&None), "—");
    }

    /// Shown verbatim rather than hidden: a value we cannot read is a surprise
    /// the operator should see.
    #[test]
    fn an_unparseable_ratio_is_shown_as_it_arrived() {
        assert_eq!(vol_multiple_cell(&Some("weird".into())), "weird");
    }

    /// Trailing zeros come from the wire's scale and carry no information.
    #[test]
    fn a_whole_multiple_does_not_show_trailing_zeros() {
        assert_eq!(vol_multiple_cell(&Some("5.00".into())), "5×");
    }

    #[test]
    fn utc_hms_reads_the_time_of_day_out_of_a_nanosecond_stamp() {
        // 1970-01-01T01:02:03Z
        assert_eq!(utc_hms(3_723 * 1_000_000_000), "01:02:03Z");
        assert_eq!(utc_hms(0), "00:00:00Z");
    }
}
