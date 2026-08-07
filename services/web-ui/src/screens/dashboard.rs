//! The Dashboard screen: connection status + a live quotes table + a
//! candlestick chart, wired to the gateway WebSocket (`ws::socket`) for live
//! data and to `api::bars` (a direct-Timescale read, see `api.rs` module
//! doc) for chart history. Quote prices render the decimal STRINGS verbatim
//! everywhere except inside `CandleChart` (money is never a float, CLAUDE.md
//! principle #4 — the chart's `f64` boundary is documented in
//! `components::chart`).
//!
//! Instrument set is a small hardcoded SP2 list — not yet user-configurable;
//! a follow-up task can promote this to a picker. The first instrument is
//! the one charted.
//!
//! This file's `web/src/...` citations (below, and in this module's tests)
//! point at the legacy React app, deleted in SP5; its last state is
//! preserved at commit `be6220a`.
//!
//! Dioxus fullstack renders this component on the server first (SSR), where
//! `ws::socket::use_gateway` (browser WebSocket) and `js_sys::Date::now()`
//! (browser clock) do not exist. Both are isolated behind small `#[cfg]`
//! -gated free functions (`use_live`, `now_ns`) that are hooks/plain-calls
//! called *unconditionally* from the component body — only their bodies
//! differ per build, so hook order stays identical within a given compiled
//! binary (a `web` build always calls the `web` variant; a `server` build
//! always calls the other) and the component compiles+renders on both.

use dioxus::prelude::*;

use crate::api::{self, BarView};
use crate::components::chart::{candle_from_strings, Candle, CandleChart};
use crate::components::NavHeader;
use crate::ws::candle::{fold_quote_into_candle, live_candle_to_chart_candle, LiveCandle};
use crate::ws::protocol::{MarketState, Status};

/// The SP2 hardcoded instrument set. `INSTRUMENTS[0]` is the charted one.
/// Also imported by `screens::trading` for its own instrument list, so a
/// change here reaches both screens. Deliberately still a 4-of-5 subset of
/// the registry (`order::ticket::instrument_choices` offers all five,
/// including `SOXL.US`) — see that module's
/// `the_instrument_list_is_the_registry_not_a_hardcoded_subset` test.
pub const INSTRUMENTS: [&str; 4] = ["BTC-USD.X", "AAPL.US", "SPY.US", "ETH-USD.X"];

/// Registry instruments an operator can ORDER but which this quote table does
/// not show (W-BL6).
///
/// Derived from the registry rather than hardcoded, so a sixth instrument
/// surfaces here automatically instead of reproducing the silent-omission bug
/// `instruments_is_a_subset_of_the_registry` was written for.
///
/// **This does not decide the product question.** Whether the quote table
/// should be a curated subset or should equal the registry is a call nobody has
/// made, and this function is correct under either answer: if the subset is
/// deliberate, naming the gap explains why `SOXL.US` has no row; if it is an
/// oversight, naming it is what makes the oversight visible. What it removes is
/// the third option — an instrument being quietly orderable with no quote and
/// nothing anywhere saying so.
pub fn unquoted_orderable() -> Vec<String> {
    crate::order::ticket::instrument_choices()
        .into_iter()
        .map(|c| c.id)
        .filter(|id| !INSTRUMENTS.contains(&id.as_str()))
        .collect()
}

/// The operator-facing sentence for [`unquoted_orderable`], or `None` when the
/// quote table already covers everything orderable.
pub fn unquoted_notice() -> Option<String> {
    let missing = unquoted_orderable();
    if missing.is_empty() {
        return None;
    }
    Some(format!(
        "Also orderable, with no quote shown here: {}. \
         Prices for these are not on this screen.",
        missing.join(", ")
    ))
}

/// How much history the chart requests, ending at "now".
const HISTORY_HOURS: i64 = 6;
const NS_PER_HOUR: i64 = 3_600_000_000_000;

/// (label, tailwind classes) for a connection [`Status`]. Each variant maps
/// to distinct text so the indicator is unambiguous at a glance.
pub fn status_label(status: Status) -> (&'static str, &'static str) {
    match status {
        Status::Open => ("live", "bg-green-100 text-green-700"),
        Status::Connecting => ("connecting…", "bg-slate-100 text-slate-500"),
        Status::Reconnecting => ("reconnecting…", "bg-amber-100 text-amber-700"),
    }
}

/// Converts server bars into chart candles, dropping any bar with an
/// unparseable OHLC field rather than failing the whole render (a single
/// bad row from the store should not blank the chart).
pub fn bars_to_candles(bars: Vec<BarView>) -> Vec<Candle> {
    bars.iter()
        .filter_map(|b| candle_from_strings(b.ts_ns, &b.open, &b.high, &b.low, &b.close))
        .collect()
}

/// Live gateway connection: real WebSocket on the `web` build, constant
/// "not connected yet" signals on the server build (SSR never opens a
/// browser socket). Both variants call `use_signal`/`use_hook`-based hooks
/// unconditionally, so hook order is stable within whichever build compiled.
#[cfg(feature = "web")]
fn use_live(instruments: Vec<String>) -> (Signal<MarketState>, Signal<Status>) {
    crate::ws::socket::use_gateway(instruments)
}

#[cfg(not(feature = "web"))]
fn use_live(_instruments: Vec<String>) -> (Signal<MarketState>, Signal<Status>) {
    let market = use_signal(MarketState::default);
    let status = use_signal(|| Status::Connecting);
    (market, status)
}

/// Current time in nanoseconds since the epoch: the browser clock on the
/// `web` build (`std::time::SystemTime::now()` panics on
/// `wasm32-unknown-unknown`), `std::time::SystemTime` on the server build
/// (no JS runtime there, but a real wall clock is available natively).
#[cfg(feature = "web")]
fn now_ns() -> i64 {
    (js_sys::Date::now() as i64).saturating_mul(1_000_000)
}

#[cfg(not(feature = "web"))]
fn now_ns() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// The `[from_ns, to_ns)` history window: the last `HISTORY_HOURS` ending
/// at "now" per [`now_ns`].
fn history_window_ns() -> (i64, i64) {
    let to_ns = now_ns();
    let from_ns = to_ns.saturating_sub(HISTORY_HOURS * NS_PER_HOUR);
    (from_ns, to_ns)
}

#[component]
pub fn Dashboard() -> Element {
    let instruments: Vec<String> = INSTRUMENTS.iter().map(|s| s.to_string()).collect();
    let charted = INSTRUMENTS[0];

    let (market, status) = use_live(instruments);

    // Frozen at mount so the bars query doesn't re-fire on every render (the
    // component re-renders on every incoming quote once live).
    let (from_ns, to_ns) = use_hook(history_window_ns);

    // `use_resource`, not `use_server_future`: this screen is mounted behind
    // `RequireAuth` + `NavHeader`, and stacking a third suspense point on
    // top of theirs hits a Dioxus 0.7.9 fullstack hydration bug (see
    // `crate::auth::RequireAuth`'s doc comment) that leaves the page
    // permanently non-interactive after a fresh load. `use_resource` never
    // suspends, so the chart always fills in after hydration instead of
    // reusing an SSR-computed value.
    let bars_resource =
        use_resource(move || api::bars(charted.to_string(), "1m".to_string(), from_ns, to_ns));

    // Fold the charted instrument's latest quote into the still-forming
    // live candle. `live_candle.peek()` (a non-reactive read) keeps this
    // effect's only tracked dependency on `market`, so writing the folded
    // result back doesn't retrigger itself.
    let mut live_candle = use_signal(|| Option::<LiveCandle>::None);
    use_effect(move || {
        let snapshot = market();
        if let Some(q) = snapshot.quotes.get(charted) {
            let prev = live_candle.peek().clone();
            live_candle.set(fold_quote_into_candle(prev, q));
        }
    });

    let (label, badge_class) = status_label(status());

    rsx! {
        div { class: "min-h-screen bg-slate-50",
            NavHeader {}
            div { class: "mx-auto max-w-5xl p-6",
                div { class: "mb-4 flex items-center gap-3",
                    h1 { class: "text-xl font-semibold text-slate-800", "Dashboard" }
                    span { class: "rounded-full px-3 py-1 text-xs font-semibold {badge_class}", "{label}" }
                }
                QuotesTable { market }
                div { class: "mt-6",
                    h2 { class: "mb-2 text-sm font-semibold text-slate-600",
                        "{charted} — 1m"
                    }
                    match bars_resource() {
                        None => rsx! {
                            div { class: "flex h-80 w-full items-center justify-center rounded-lg border border-slate-200 bg-slate-50 text-slate-400",
                                "Loading chart…"
                            }
                        },
                        Some(Err(_)) => rsx! {
                            div { class: "rounded-md bg-red-50 p-4 text-sm text-red-700",
                                "Could not load chart history. Please try again."
                            }
                        },
                        Some(Ok(bars)) => {
                            let history = bars_to_candles(bars);
                            let live = live_candle().as_ref().and_then(live_candle_to_chart_candle);
                            let candles = crate::components::chart::merge_history_and_live(history, live);
                            rsx! {
                                CandleChart { candles }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Renders one quote field (bid, ask, or mid) for display: `—` when the
/// instrument has no row at all, *and* when the row exists but this
/// particular field is empty — e.g. crypto quotes carry `mid` from a
/// different feed than `bid_px`/`ask_px` (`ws::protocol::QuoteUpdate`), so a
/// mid-only crypto quote leaves `bid_px`/`ask_px` empty while `mid` is
/// populated. An empty field must stay visibly empty, never be filled in
/// with a different field's value: React echoed `mid` into both price cells
/// for exactly this case (`web/src/screens/QuotesTable.tsx:9-11`), which
/// fabricates a bid and an ask that never existed — worse than showing they
/// are absent. Matches the row-level `unwrap_or("—")` convention this
/// replaces, and the same em-dash-for-empty convention
/// `screens::trading::qty_cell`/`non_empty` use for the same reason.
fn price_cell(value: Option<&str>) -> &str {
    match value {
        Some(v) if !v.is_empty() => v,
        _ => "—",
    }
}

#[component]
fn QuotesTable(market: Signal<MarketState>) -> Element {
    let quotes = market();
    rsx! {
        div { class: "overflow-x-auto rounded-md bg-white shadow-sm",
            table { class: "min-w-full divide-y divide-slate-200 text-left text-sm",
                thead { class: "bg-slate-100 text-xs font-semibold uppercase text-slate-500",
                    tr {
                        th { class: "px-4 py-2", "Instrument" }
                        th { class: "px-4 py-2", "Bid" }
                        th { class: "px-4 py-2", "Ask" }
                        th { class: "px-4 py-2", "Mid" }
                    }
                }
                tbody { class: "divide-y divide-slate-100",
                    for instrument in INSTRUMENTS.iter() {
                        {
                            let row = quotes.quotes.get(*instrument);
                            let bid = price_cell(row.map(|q| q.bid_px.as_str()));
                            let ask = price_cell(row.map(|q| q.ask_px.as_str()));
                            let mid = price_cell(row.map(|q| q.mid.as_str()));
                            rsx! {
                                tr { key: "{instrument}",
                                    td { class: "px-4 py-2 font-mono", "{instrument}" }
                                    td { class: "px-4 py-2 font-mono", "{bid}" }
                                    td { class: "px-4 py-2 font-mono", "{ask}" }
                                    td { class: "px-4 py-2 font-mono", "{mid}" }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(notice) = unquoted_notice() {
                p { class: "px-4 py-2 text-xs text-slate-500", role: "note", "{notice}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// W-BL6. `SOXL.US` is orderable through the ticket and has no quote row,
    /// and until now nothing anywhere said so. This does NOT assert the table
    /// should equal the registry -- that product call is still open -- only
    /// that whatever is missing is NAMED rather than silently absent.
    #[test]
    fn instruments_orderable_without_a_quote_row_are_named() {
        let missing = unquoted_orderable();
        assert!(
            missing.contains(&"SOXL.US".to_string()),
            "SOXL.US is orderable and unquoted, so it must be named: {missing:?}"
        );
        let notice = unquoted_notice().expect("a gap exists, so there must be a notice");
        assert!(notice.contains("SOXL.US"), "{notice}");
    }

    /// The set is DERIVED, never hardcoded: a sixth registry instrument must
    /// appear here on its own. Hardcoding the gap would reproduce exactly the
    /// silent-omission bug this pair of tests exists to prevent.
    #[test]
    fn the_gap_is_derived_from_the_registry_not_hardcoded() {
        let registry: std::collections::BTreeSet<String> =
            crate::order::ticket::instrument_choices()
                .into_iter()
                .map(|c| c.id)
                .collect();
        let shown: std::collections::BTreeSet<String> =
            INSTRUMENTS.iter().map(|s| s.to_string()).collect();
        let expected: Vec<String> = registry.difference(&shown).cloned().collect();
        let mut got = unquoted_orderable();
        got.sort();
        assert_eq!(got, expected);
    }

    /// A table that already covers everything orderable must render NO notice.
    /// A permanent "some things are missing" line that is never true is noise,
    /// and noise is how an operator learns to stop reading notices.
    #[test]
    fn no_notice_is_rendered_when_nothing_is_missing() {
        let all: Vec<String> = crate::order::ticket::instrument_choices()
            .into_iter()
            .map(|c| c.id)
            .collect();
        let missing: Vec<String> = all
            .iter()
            .filter(|id| !INSTRUMENTS.contains(&id.as_str()))
            .cloned()
            .collect();
        // Guard the guard: if the sets ever coincide, `unquoted_notice` must be
        // None rather than an empty-list sentence.
        if missing.is_empty() {
            assert!(unquoted_notice().is_none());
        } else {
            assert!(unquoted_notice().is_some());
        }
    }

    #[test]
    fn status_variants_map_to_distinct_labels() {
        let (open_label, _) = status_label(Status::Open);
        let (connecting_label, _) = status_label(Status::Connecting);
        let (reconnecting_label, _) = status_label(Status::Reconnecting);

        assert_eq!(open_label, "live");
        assert_eq!(connecting_label, "connecting…");
        assert_eq!(reconnecting_label, "reconnecting…");
        assert_ne!(open_label, connecting_label);
        assert_ne!(open_label, reconnecting_label);
        assert_ne!(connecting_label, reconnecting_label);
    }

    #[test]
    fn bars_to_candles_drops_unparseable_rows() {
        let bars = vec![
            BarView {
                ts_ns: 1,
                open: "100".into(),
                high: "101".into(),
                low: "99".into(),
                close: "100.5".into(),
                volume: "5".into(),
            },
            BarView {
                ts_ns: 2,
                open: "not-a-number".into(),
                high: "101".into(),
                low: "99".into(),
                close: "100.5".into(),
                volume: "5".into(),
            },
        ];

        let candles = bars_to_candles(bars);

        assert_eq!(candles.len(), 1);
        assert_eq!(candles[0].ts_ns, 1);
        assert_eq!(candles[0].close, 100.5);
    }

    #[test]
    fn bars_to_candles_empty_input_yields_empty_output() {
        assert_eq!(bars_to_candles(Vec::new()), Vec::new());
    }

    #[test]
    fn eth_usd_is_in_the_instrument_set() {
        // order::ticket offers all five registry instruments, so an
        // instrument missing here means an operator can place an order with
        // no visible quote for it.
        assert!(INSTRUMENTS.contains(&"ETH-USD.X"));
    }

    #[test]
    fn instruments_is_a_subset_of_the_registry() {
        // ETH-USD.X went missing from this hand-maintained const with no
        // compiled link back to the registry to catch it -- only prose in
        // two files (this const's doc comment and
        // order::ticket::the_instrument_list_is_the_registry_not_a_hardcoded_subset's).
        // A sixth registry instrument would reproduce the identical
        // accidental-omission bug silently. This does not assert
        // INSTRUMENTS *equals* the registry -- showing a curated subset in
        // the quote table may be intentional, and widening it is a product
        // call nobody has made -- only that everything this const names is
        // real: nothing shown here can be an id the registry does not
        // actually offer, and (transitively, since instrument_choices()
        // sources from the registry) the ticket can always resolve it.
        let registry_ids: std::collections::BTreeSet<String> =
            crate::order::ticket::instrument_choices()
                .into_iter()
                .map(|c| c.id)
                .collect();
        for id in INSTRUMENTS.iter() {
            assert!(
                registry_ids.contains(*id),
                "{id} is in dashboard::INSTRUMENTS but not in the registry"
            );
        }
    }

    #[test]
    fn price_cell_renders_dash_when_the_row_is_absent() {
        assert_eq!(price_cell(None), "—");
    }

    #[test]
    fn price_cell_renders_dash_when_the_field_is_present_but_empty() {
        assert_eq!(price_cell(Some("")), "—");
    }

    #[test]
    fn price_cell_renders_the_value_when_present() {
        assert_eq!(price_cell(Some("100.25")), "100.25");
    }

    #[test]
    fn price_cell_does_not_fabricate_bid_ask_from_a_mid_only_quote() {
        // The exact defect: a mid-only crypto quote (empty bid_px/ask_px,
        // populated mid) must not echo mid into the bid/ask cells the way
        // React did (web/src/screens/QuotesTable.tsx:9-11).
        let q = crate::ws::protocol::QuoteUpdate {
            instrument_id: "BTC-USD.X".into(),
            bid_px: "".into(),
            bid_sz: "".into(),
            ask_px: "".into(),
            ask_sz: "".into(),
            mid: "65000.50".into(),
            ts_ns: 1,
        };
        let row = Some(&q);
        assert_eq!(price_cell(row.map(|q| q.bid_px.as_str())), "—");
        assert_eq!(price_cell(row.map(|q| q.ask_px.as_str())), "—");
        assert_eq!(price_cell(row.map(|q| q.mid.as_str())), "65000.50");
    }
}
