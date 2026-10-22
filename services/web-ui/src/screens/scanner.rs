//! The scanner screen: three boards, one per window of the session day (#227).
//!
//! - **Pre-market** (04:00–09:30 ET) and **regular** (09:30–16:00 ET) rank
//!   the whole tradable US equity universe by its gap from yesterday's close.
//! - **After-hours** (16:00–20:00 ET) ranks it by the move since TODAY's
//!   close, a different number shown in its own column beside the gap.
//!
//! The server ranks; this screen filters. That split is deliberate — the
//! thresholds an operator wants change by the morning, and keeping them client
//! side means changing one costs a keystroke rather than a redeploy.
//!
//! # Three different empty states, and they must not look alike
//!
//! - **Loading** — the fetch is in flight.
//! - **Failed** — core-api answered `503`; we cannot tell whether anything
//!   gapped. Rendered as an error, alone, never above a table.
//! - **No scan** — core-api answered `200` with `scan: null`. There genuinely
//!   is no current board for that window, which is its normal state outside
//!   its hours.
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

use crate::api::{scan_board, ScanDocument, ScanRow};
use crate::ideas::AnalyzeNext;

/// One board. The scanner service publishes each under its own key, and
/// core-api serves it at `/scanner/{name}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanWindow {
    PreMarket,
    Regular,
    AfterHours,
}

impl ScanWindow {
    pub const ALL: [ScanWindow; 3] = [
        ScanWindow::PreMarket,
        ScanWindow::Regular,
        ScanWindow::AfterHours,
    ];

    /// The wire name: core-api's path segment and the document's `window`.
    pub fn name(self) -> &'static str {
        match self {
            ScanWindow::PreMarket => "premarket",
            ScanWindow::Regular => "regular",
            ScanWindow::AfterHours => "afterhours",
        }
    }

    fn label(self) -> &'static str {
        match self {
            ScanWindow::PreMarket => "Pre-market",
            ScanWindow::Regular => "Regular",
            ScanWindow::AfterHours => "After-hours",
        }
    }

    /// A full session day's hours for this window, in minutes after midnight
    /// Eastern. The scanner follows the exchange calendar, so on an early
    /// close (13:00) its windows move and these do not; the screen says so
    /// wherever it relies on them.
    fn minutes(self) -> (u32, u32) {
        match self {
            ScanWindow::PreMarket => (4 * 60, 9 * 60 + 30),
            ScanWindow::Regular => (9 * 60 + 30, 16 * 60),
            ScanWindow::AfterHours => (16 * 60, 20 * 60),
        }
    }

    fn hours_text(self) -> &'static str {
        match self {
            ScanWindow::PreMarket => "04:00–09:30 ET",
            ScanWindow::Regular => "09:30–16:00 ET",
            ScanWindow::AfterHours => "16:00–20:00 ET",
        }
    }

    /// The window a full weekday session is in at `ts_ns`, by the clock alone.
    pub fn at(ts_ns: i64) -> Option<ScanWindow> {
        let (weekday, minutes) = crate::components::ui::eastern_weekday_minutes(ts_ns);
        if !(1..=5).contains(&weekday) {
            return None;
        }
        ScanWindow::ALL.into_iter().find(|w| {
            let (open, close) = w.minutes();
            (open..close).contains(&minutes)
        })
    }

    /// The figure the board ranks by: the gap before and during the session,
    /// the change since the close after it.
    pub fn ranked_move(self, row: &ScanRow) -> Option<&str> {
        match self {
            ScanWindow::PreMarket | ScanWindow::Regular => Some(&row.gap_pct),
            ScanWindow::AfterHours => row.chg_vs_close_pct.as_deref(),
        }
    }
}

/// Which tab an arrow/Home/End keypress moves to from `current`, or `None`
/// for any other key (left alone, so Tab and Enter keep working). Left/Right
/// wrap, per the ARIA Authoring Practices tabs pattern `screens::factory`
/// follows.
fn next_window(key: &Key, current: ScanWindow) -> Option<ScanWindow> {
    let all = ScanWindow::ALL;
    let n = all.len();
    let i = all.iter().position(|w| *w == current)?;
    let next = match key {
        Key::ArrowRight => (i + 1) % n,
        Key::ArrowLeft => (i + n - 1) % n,
        Key::Home => 0,
        Key::End => n - 1,
        _ => return None,
    };
    Some(all[next])
}

fn tab_class(active: bool) -> &'static str {
    if active {
        "border-b-2 border-slate-800 px-3 py-2 text-sm font-semibold text-slate-800"
    } else {
        "border-b-2 border-transparent px-3 py-2 text-sm font-medium text-slate-500 \
         transition hover:text-slate-700"
    }
}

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
    /// On the board's ranked move ([`ScanWindow::ranked_move`]).
    pub min_move_abs: Option<Decimal>,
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
pub fn passes(row: &ScanRow, f: &Filters, window: ScanWindow) -> bool {
    let moved = window
        .ranked_move(row)
        .and_then(|m| Decimal::from_str(m).ok());
    if let (Some(min), Some(moved)) = (f.min_move_abs, moved) {
        if moved.abs() < min {
            return false;
        }
    }
    if let Some(min) = f.min_vol {
        // An unknown volume is not a small one. A mover whose volume the
        // vendor has not published yet is exactly the row an operator wants
        // to see.
        if let Some(v) = row.window_vol {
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

/// The Vol / ADV20 header's tooltip. Says what the ratio is and is not, and
/// how old its base is, so a stale or missing ADV20 reads as such.
pub fn adv20_title(facts_as_of: Option<&str>) -> String {
    let base = match facts_as_of {
        Some(d) => format!("the 20-session average daily volume to {d}"),
        None => "the 20-session average daily volume, which this board has none of \
                 (the nightly universe facts were not read)"
            .to_string(),
    };
    format!(
        "Volume in this window so far as a multiple of {base}. \
         Not relative volume: it compares part of a day against a whole one."
    )
}

/// A move cell's classes: coloured by sign and bold when it is the column
/// the board ranks by, plain otherwise.
fn move_class(v: Option<&str>, ranked: bool) -> &'static str {
    match (ranked, v.map(|s| s.starts_with('-'))) {
        (true, Some(false)) => "px-4 py-2 font-mono font-semibold text-emerald-700",
        (true, Some(true)) => "px-4 py-2 font-mono font-semibold text-red-700",
        _ => "px-4 py-2 font-mono",
    }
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

/// Whether `window`'s board should be publishing at `ts_ns`, by a full
/// weekday session's hours. Holidays and early closes are not known here; the
/// warning says so.
pub fn scanner_should_be_publishing(window: ScanWindow, ts_ns: i64) -> bool {
    ScanWindow::at(ts_ns) == Some(window)
}

#[component]
pub fn Scanner() -> Element {
    // The board open on arrival is the one the clock says is live; outside
    // every window, the pre-market one.
    let mut window = use_signal(|| {
        ScanWindow::at(crate::components::ui::now_ns()).unwrap_or(ScanWindow::PreMarket)
    });
    // `use_resource`, never `use_server_future`: this sits behind
    // `RequireAuth` + `NavHeader`, and a third suspense point on top of theirs
    // hits the Dioxus 0.7.9 fullstack hydration bug documented on
    // `crate::auth::RequireAuth`, which leaves the page permanently dead.
    // `window()` is read inside the future, so a tab click restarts it.
    let tick = use_refresh_tick();
    let scan = use_resource(move || async move {
        let _ = tick();
        scan_board(window().name().to_string()).await
    });

    let mut min_gap = use_signal(String::new);
    let mut min_vol = use_signal(String::new);
    let mut min_price = use_signal(String::new);
    let mut max_price = use_signal(String::new);

    let w = window();
    let filters = Filters {
        min_move_abs: bound(&min_gap()),
        min_vol: vol_bound(&min_vol()),
        min_price: bound(&min_price()),
        max_price: bound(&max_price()),
    };

    rsx! {
        div { class: "min-w-0",
            div { class: "mx-auto max-w-6xl p-6",
                h1 { class: "mb-1 text-2xl font-bold tracking-tight text-slate-900", "Scanner" }
                p { class: "mb-4 text-sm text-slate-500",
                    if w == ScanWindow::AfterHours {
                        "Every tradable US equity, ranked by the size of its move since today's close. Scans 16:00–20:00 ET on session days (13:00–17:00 on an early close)."
                    } else {
                        "Every tradable US equity, ranked by the size of its move against the previous close. Scans {w.hours_text()} on session days."
                    }
                }
                // Real tabs, with the roving tabindex and arrow keys
                // `screens::factory` uses (F-BL1).
                div {
                    class: "mb-4 flex gap-1 border-b border-slate-200",
                    role: "tablist",
                    aria_label: "scanner window",
                    for tab in ScanWindow::ALL {
                        button {
                            key: "{tab.name()}",
                            r#type: "button",
                            role: "tab",
                            aria_selected: "{w == tab}",
                            tabindex: if w == tab { "0" } else { "-1" },
                            class: tab_class(w == tab),
                            onclick: move |_| window.set(tab),
                            onkeydown: move |evt| {
                                if let Some(next) = next_window(&evt.key(), tab) {
                                    evt.prevent_default();
                                    window.set(next);
                                }
                            },
                            "{tab.label()}"
                        }
                    }
                }

                div { class: "mb-4 flex flex-wrap items-end gap-3 rounded-xl border border-slate-200 bg-white p-4",
                    FilterBox {
                        label: if w == ScanWindow::AfterHours { "Min |chg| %" } else { "Min |gap| %" },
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
                    // core-api could not read the board. NOT "nothing moved".
                    Some(Err(_)) => rsx! {
                        div { class: "rounded-md bg-red-50 p-4 text-sm text-red-700",
                            "Could not load the scan. The scanner cache is unreachable, so it is unknown whether anything is moving."
                        }
                    },
                    Some(Ok(resp)) => match resp.scan {
                        None => rsx! {
                            if scanner_should_be_publishing(w, crate::components::ui::now_ns()) {
                                // Gap #66: a dead or disabled scanner used to read
                                // exactly like "outside the window".
                                div { class: "rounded-md border border-amber-300 bg-amber-50 p-4 text-sm text-amber-900", role: "status",
                                    "No {w.label().to_lowercase()} scan, but the scanner should be publishing it now ({w.hours_text()} on weekdays). \
                                     It may be disabled or stopped on this host. On a market holiday or an early close this is expected."
                                }
                            } else {
                                div { class: "rounded-md bg-slate-100 p-4 text-sm text-slate-600",
                                    "No current {w.label().to_lowercase()} scan. The scanner publishes it {w.hours_text()} on session days."
                                }
                            }
                        },
                        // A board whose `window` names another window is not
                        // shown under this tab. Empty means a board from before
                        // #227, which was always pre-market.
                        Some(doc) if !shows_under(&doc, w) => rsx! {
                            div { class: "rounded-md bg-red-50 p-4 text-sm text-red-700",
                                "The scanner returned a {doc.window} board for the {w.label().to_lowercase()} tab, so it is not shown."
                            }
                        },
                        Some(doc) => rsx! {
                            ScanBoard { doc, filters, window: w }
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

/// Whether a board belongs under `window`'s tab. A board published before
/// #227 has no `window` and was always pre-market.
pub fn shows_under(doc: &ScanDocument, window: ScanWindow) -> bool {
    match doc.window.as_str() {
        "" => window == ScanWindow::PreMarket,
        w => w == window.name(),
    }
}

#[component]
fn ScanBoard(doc: ScanDocument, filters: Filters, window: ScanWindow) -> Element {
    // The ticket's own instrument list, to tell which rows it can name (#230).
    let choices = use_hook(crate::order::ticket::instrument_choices);
    let shown: Vec<&ScanRow> = doc
        .rows
        .iter()
        .filter(|r| passes(r, &filters, window))
        .collect();
    let generated = utc_hms(doc.generated_at_ns);
    let after_hours = window == ScanWindow::AfterHours;
    let adv20_title = adv20_title(doc.facts_as_of.as_deref());
    let vol_header = match window {
        ScanWindow::PreMarket => "Pre-market vol",
        ScanWindow::Regular => "Session vol",
        ScanWindow::AfterHours => "After-hours vol",
    };

    rsx! {
        // The board's own provenance. `full_tape: false` means it was built
        // from IEX, which carries a small fraction of pre-market volume — the
        // ranking is then noise, and saying so beats letting someone trade on
        // it.
        if !doc.full_tape {
            div { class: "mb-3 rounded-md bg-amber-50 p-3 text-sm text-amber-800",
                "This board was built from the "
                span { class: "font-mono font-semibold", "{doc.feed}" }
                " feed, which carries only a fraction of the market's volume, and least of all outside the session. Set SCANNER_DATA_FEED=sip for a ranking that reflects the market."
            }
        }

        div { class: "mb-2 flex flex-wrap gap-4 text-xs text-slate-500",
            span { "Generated " span { class: "font-mono", "{generated}" } }
            span { "Feed " span { class: "font-mono", "{doc.feed}" } }
            span { "Scanned {doc.scanned}" }
            span { "Ranked {doc.ranked}" }
            // Published so "nothing moved" and "we could not tell" stay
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
                            if after_hours {
                                th { class: "px-4 py-2", "Close" }
                                th { class: "px-4 py-2", "Chg vs close %" }
                            }
                            th { class: "px-4 py-2", "{vol_header}" }
                            th { class: "px-4 py-2", "Vol / prev day" }
                            th { class: "px-4 py-2", title: "{adv20_title}", "Vol / ADV20" }
                            th { class: "px-4 py-2", "Spread %" }
                            th { class: "px-4 py-2", title: "Fill the order ticket with this row: a day limit at its last price. Nothing is sent.", "Ticket" }
                            th { class: "px-4 py-2", title: "Ask the agents for a trade idea on this symbol, as Analyze on the Ideas screen does. It uses one of today's analyses; nothing is sent to the broker.", "Idea" }
                        }
                    }
                    tbody { class: "divide-y divide-slate-100",
                        for row in shown.iter() {
                            {
                                let vol = vol_cell(row.window_vol);
                                let frac = vol_multiple_cell(&row.vol_frac_prev_day);
                                let x_adv20 = vol_multiple_cell(&row.vol_x_adv20);
                                let spread = cell(&row.spread_pct);
                                let close = cell(&row.session_close);
                                let chg = cell(&row.chg_vs_close_pct);
                                // The ranked column is the bold, coloured one.
                                let gap_class = move_class(Some(&row.gap_pct), !after_hours);
                                let chg_class = move_class(row.chg_vs_close_pct.as_deref(), after_hours);
                                rsx! {
                                    tr { key: "{row.symbol}",
                                        td { class: "px-4 py-2 font-semibold text-slate-800 whitespace-nowrap",
                                            "{row.symbol}"
                                            if let Some(split) = &row.split {
                                                span {
                                                    class: "ml-2 rounded bg-amber-100 px-1.5 py-0.5 text-xs font-normal text-amber-800",
                                                    title: "Splits {split} today: the previous close is on today's share basis",
                                                    "split {split}"
                                                }
                                            }
                                        }
                                        td { class: "px-4 py-2 font-mono", "{row.last}" }
                                        td { class: "px-4 py-2 font-mono", "{row.prev_close}" }
                                        td { class: gap_class, "{row.gap_pct}" }
                                        if after_hours {
                                            td { class: "px-4 py-2 font-mono", "{close}" }
                                            td { class: chg_class, "{chg}" }
                                        }
                                        td { class: "px-4 py-2 font-mono", "{vol}" }
                                        td { class: "px-4 py-2 font-mono", "{frac}" }
                                        td { class: "px-4 py-2 font-mono", "{x_adv20}" }
                                        td { class: "px-4 py-2 font-mono", "{spread}" }
                                        td { class: "px-4 py-2 whitespace-nowrap text-xs",
                                            match crate::order::from_scan::instrument(&choices, &row.symbol) {
                                                Ok(_) => rsx! {
                                                    Link {
                                                        class: "mr-2 font-semibold text-emerald-700 underline",
                                                        to: crate::app::Route::TradingScan { symbol: row.symbol.clone(), side: "buy".into(), limit: row.last.clone() },
                                                        "Buy"
                                                    }
                                                    Link {
                                                        class: "font-semibold text-red-700 underline",
                                                        to: crate::app::Route::TradingScan { symbol: row.symbol.clone(), side: "sell".into(), limit: row.last.clone() },
                                                        "Sell"
                                                    }
                                                },
                                                Err(why) => rsx! {
                                                    span { class: "text-slate-400", title: "{why}", "—" }
                                                },
                                            }
                                        }
                                        td { class: "px-4 py-2 text-xs",
                                            match crate::ideas::normalize_symbol(&row.symbol) {
                                                Some(symbol) => rsx! { AnalyzeCell { symbol } },
                                                None => rsx! {
                                                    span { class: "text-slate-400", title: "Not a US stock or ETF symbol", "—" }
                                                },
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
    }
}

/// One row's Analyze: asks the agents for a trade idea on `symbol` exactly as
/// the Ideas screen's form does (`analyze_idea`), then opens the idea. It
/// spends one of today's analyses, which core-api counts and caps; nothing
/// is sent to the broker.
///
/// A symbol the account holds is refused first (409). Analyzing it anyway is
/// a second, explicit click, as the form's "Even if I already hold it" is.
#[component]
fn AnalyzeCell(symbol: String) -> Element {
    let csrf = crate::csrf::use_csrf_state();
    let mut busy = use_signal(|| false);
    let mut held = use_signal(|| false);
    let mut notice = use_signal(|| Option::<(bool, String)>::None);
    let navigator = use_navigator();
    let token = csrf.token().map(str::to_string);
    let shown = symbol.clone();

    rsx! {
        button {
            r#type: "button",
            disabled: busy() || csrf.is_pending(),
            class: "font-semibold text-brand-strong underline disabled:opacity-50",
            onclick: move |_| {
                if busy() { return; }
                busy.set(true);
                notice.set(None);
                let sym = symbol.clone();
                let allow_held = held();
                let token = token.clone();
                spawn(async move {
                    let outcome = crate::api::analyze_idea(sym.clone(), allow_held, token)
                        .await
                        .map_err(|e| e.to_string());
                    match crate::ideas::after_analyze(&sym, outcome) {
                        AnalyzeNext::Open(id) => {
                            navigator.push(crate::app::Route::IdeaDetail { id });
                        }
                        AnalyzeNext::Held => held.set(true),
                        AnalyzeNext::Notice(ok, text) => notice.set(Some((ok, text))),
                    }
                    busy.set(false);
                });
            },
            if busy() { "Queuing…" } else if held() { "Analyze anyway" } else { "Analyze" }
        }
        if held() {
            span { class: "ml-2 text-amber-700", "You hold {shown}" }
        }
        if let Some((ok, text)) = notice() {
            span { class: if ok { "ml-2 text-slate-600" } else { "ml-2 text-red-600" }, "{text}" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use ScanWindow::{AfterHours, PreMarket, Regular};

    /// Tue 2026-10-06 (EDT) at `h:m` ET, in nanoseconds.
    fn tue(h: i64, m: i64) -> i64 {
        // 2026-10-06T00:00:00-04:00 = 1_791_259_200 s.
        (1_791_259_200 + h * 3_600 + m * 60) * 1_000_000_000
    }

    #[test]
    fn each_window_publishes_on_weekdays_in_its_own_hours() {
        assert_eq!(ScanWindow::at(tue(8, 0)), Some(PreMarket));
        assert_eq!(ScanWindow::at(tue(9, 29)), Some(PreMarket));
        assert_eq!(ScanWindow::at(tue(9, 30)), Some(Regular));
        assert_eq!(ScanWindow::at(tue(11, 41)), Some(Regular));
        assert_eq!(ScanWindow::at(tue(15, 59)), Some(Regular));
        assert_eq!(ScanWindow::at(tue(16, 0)), Some(AfterHours));
        assert_eq!(ScanWindow::at(tue(19, 59)), Some(AfterHours));
        assert_eq!(ScanWindow::at(tue(20, 0)), None);
        assert_eq!(ScanWindow::at(tue(3, 59)), None);
        assert!(scanner_should_be_publishing(PreMarket, tue(8, 0)));
        assert!(!scanner_should_be_publishing(PreMarket, tue(11, 41)));
        assert!(scanner_should_be_publishing(Regular, tue(11, 41)));
        // Sat 2026-10-03 08:00 ET.
        assert_eq!(ScanWindow::at(1_791_028_800_000_000_000), None);
    }

    #[test]
    fn arrow_keys_wrap_across_the_three_tabs() {
        assert_eq!(next_window(&Key::ArrowRight, AfterHours), Some(PreMarket));
        assert_eq!(next_window(&Key::ArrowLeft, PreMarket), Some(AfterHours));
        assert_eq!(next_window(&Key::End, PreMarket), Some(AfterHours));
        assert_eq!(next_window(&Key::Home, AfterHours), Some(PreMarket));
        assert_eq!(next_window(&Key::Enter, Regular), None);
    }

    /// The tab names are core-api's path segments; the screen asks for no
    /// other.
    #[test]
    fn each_tab_asks_for_its_own_board() {
        let names: Vec<_> = ScanWindow::ALL.iter().map(|w| w.name()).collect();
        assert_eq!(names, ["premarket", "regular", "afterhours"]);
    }

    fn doc(window: &str) -> ScanDocument {
        serde_json::from_str(&format!(
            r#"{{"window":"{window}","generated_at_ns":1,"feed":"sip","full_tape":true,"scanned":1,"ranked":0,"unrankable":0,"rows":[]}}"#
        ))
        .unwrap()
    }

    /// A board is shown only under its own tab: the after-hours change and the
    /// pre-market gap are different measurements.
    #[test]
    fn a_board_is_shown_only_under_its_own_tab() {
        assert!(shows_under(&doc("afterhours"), AfterHours));
        assert!(!shows_under(&doc("afterhours"), Regular));
        assert!(!shows_under(&doc("regular"), PreMarket));
        // From before #227: always pre-market.
        assert!(shows_under(&doc(""), PreMarket));
        assert!(!shows_under(&doc(""), AfterHours));
    }

    /// A board published before #227 named the volume `premkt_vol` and had
    /// no after-hours columns. It must still render.
    #[test]
    fn a_row_from_before_the_windows_still_decodes() {
        let old = r#"{"symbol":"A","last":"5","prev_close":"4","gap_pct":"25","premkt_vol":1200,"vol_frac_prev_day":"0.1","spread_pct":null,"reference":"daily"}"#;
        let new = r#"{"symbol":"A","last":"5","prev_close":"4","gap_pct":"25","session_close":"4.8","chg_vs_close_pct":"4.1667","window_vol":1200,"vol_frac_prev_day":"0.1","spread_pct":null,"reference":"prev_daily"}"#;

        let old: ScanRow = serde_json::from_str(old).unwrap();
        let new: ScanRow = serde_json::from_str(new).unwrap();

        assert_eq!(old.window_vol, Some(1200));
        assert_eq!(old.chg_vs_close_pct, None);
        assert_eq!(new.window_vol, Some(1200));
        assert_eq!(new.chg_vs_close_pct.as_deref(), Some("4.1667"));
    }

    /// F-41: the scanner writes `"split":"1:60"` on a row it adjusted
    /// (`scanner::rank` pins the same key) and nothing on any other.
    #[test]
    fn a_split_row_carries_its_ratio_and_others_none() {
        let split = r#"{"symbol":"AMTD","last":"26.21","prev_close":"29.874","gap_pct":"-12.2648","reference":"prev_daily","split":"1:60"}"#;
        let plain =
            r#"{"symbol":"A","last":"5","prev_close":"4","gap_pct":"25","reference":"prev_daily"}"#;

        let split: ScanRow = serde_json::from_str(split).unwrap();
        let plain: ScanRow = serde_json::from_str(plain).unwrap();

        assert_eq!(split.split.as_deref(), Some("1:60"));
        assert_eq!(plain.split, None);
    }

    fn row(symbol: &str, gap: &str, last: &str, vol: Option<u64>) -> ScanRow {
        ScanRow {
            symbol: symbol.to_string(),
            last: last.to_string(),
            prev_close: "100".to_string(),
            gap_pct: gap.to_string(),
            session_close: None,
            chg_vs_close_pct: None,
            window_vol: vol,
            vol_frac_prev_day: None,
            adv20: None,
            vol_x_adv20: None,
            spread_pct: None,
            reference: "prev_daily".to_string(),
            split: None,
        }
    }

    fn gap_at_least(v: &str) -> Filters {
        Filters {
            min_move_abs: Some(Decimal::from_str(v).unwrap()),
            ..Default::default()
        }
    }

    /// After hours the move box filters the change since the close, not the
    /// day's gap: a name up 30% on the day and flat since 16:00 is not an
    /// after-hours mover.
    #[test]
    fn after_hours_the_move_filter_reads_the_change_since_the_close() {
        let mut day_mover = row("DAY", "30", "130", None);
        day_mover.chg_vs_close_pct = Some("0.1".into());
        let mut late_mover = row("LATE", "1", "101", None);
        late_mover.chg_vs_close_pct = Some("-6".into());
        let f = gap_at_least("5");

        assert!(!passes(&day_mover, &f, AfterHours));
        assert!(passes(&late_mover, &f, AfterHours));
        assert!(passes(&day_mover, &f, Regular));
        assert!(!passes(&late_mover, &f, Regular));
    }

    /// A board from before #231 has no ADV20 fields; it still decodes, and
    /// its header says the base is missing rather than implying one.
    #[test]
    fn a_board_without_universe_facts_says_so() {
        let d = doc("premarket");
        assert_eq!(d.facts_as_of, None);
        assert!(adv20_title(None).contains("none of"));
        assert!(adv20_title(Some("2026-10-16")).contains("to 2026-10-16"));
        assert!(adv20_title(Some("2026-10-16")).contains("Not relative volume"));
    }

    #[test]
    fn only_the_ranked_column_is_coloured() {
        assert!(move_class(Some("2.5"), true).contains("emerald"));
        assert!(move_class(Some("-2.5"), true).contains("red"));
        assert!(!move_class(Some("-2.5"), false).contains("red"));
        assert!(!move_class(None, true).contains("emerald"));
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

        for w in ScanWindow::ALL {
            assert!(passes(&r, &Filters::default(), w));
        }
    }

    /// The filter is on the SIZE of the move: a -30% gap is as interesting as
    /// a +30% one, and a min-gap box must not quietly hide every loser.
    #[test]
    fn the_gap_filter_is_on_magnitude_so_losers_survive_it() {
        assert!(passes(
            &row("DOWN", "-30", "5", None),
            &gap_at_least("10"),
            PreMarket
        ));
        assert!(passes(
            &row("UP", "30", "5", None),
            &gap_at_least("10"),
            PreMarket
        ));
        assert!(!passes(
            &row("FLAT", "-2", "5", None),
            &gap_at_least("10"),
            PreMarket
        ));
    }

    #[test]
    fn the_price_range_bounds_both_ends() {
        let f = Filters {
            min_price: Some(Decimal::from_str("1").unwrap()),
            max_price: Some(Decimal::from_str("20").unwrap()),
            ..Default::default()
        };

        assert!(passes(&row("OK", "50", "4.12", None), &f, PreMarket));
        assert!(!passes(&row("PENNY", "900", "0.008", None), &f, PreMarket));
        assert!(!passes(&row("PRICEY", "50", "310.22", None), &f, PreMarket));
    }

    #[test]
    fn the_volume_filter_excludes_thin_rows() {
        let f = Filters {
            min_vol: Some(50_000),
            ..Default::default()
        };

        assert!(passes(
            &row("BUSY", "10", "5", Some(2_000_000)),
            &f,
            Regular
        ));
        assert!(!passes(&row("THIN", "10", "5", Some(100)), &f, Regular));
    }

    /// An unknown volume is not a small one. A mover whose volume the vendor
    /// has not published yet is exactly the row worth seeing.
    #[test]
    fn an_unknown_volume_is_not_treated_as_below_the_threshold() {
        let f = Filters {
            min_vol: Some(50_000),
            ..Default::default()
        };

        assert!(passes(&row("UNKNOWN", "10", "5", None), &f, AfterHours));
    }

    /// Hiding a row because one of its fields would not parse makes it
    /// invisible with nothing to say so.
    #[test]
    fn an_unparseable_value_leaves_its_own_filter_unapplied() {
        let r = row("WEIRD", "not-a-number", "also-not", Some(1));

        assert!(passes(&r, &gap_at_least("10"), PreMarket));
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
