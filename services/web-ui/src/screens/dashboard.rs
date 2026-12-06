//! The Dashboard screen: connection status + a live quotes table + a
//! candlestick chart, wired to the gateway WebSocket (`ws::socket`) for live
//! data and to `api::bars` (a direct-Timescale read, see `api.rs` module
//! doc) for chart history. Quote prices render the decimal STRINGS verbatim
//! everywhere except inside `CandleChart` (money is never a float, CLAUDE.md
//! principle #4 — the chart's `f64` boundary is documented in
//! `components::chart`).
//!
//! The instrument set is the registry in full (`instruments()`, W-BL6) rather
//! than the hardcoded SP2 subset it began as. `CHARTED_INSTRUMENT` names the
//! charted one explicitly.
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
use crate::components::account_panel::AccountPanel;
use crate::components::chart::{candle_from_strings, Candle, CandleChart};
use crate::ws::candle::{fold_quote_into_candle, live_candle_to_chart_candle, LiveCandle};
use crate::ws::protocol::{MarketState, Status};

/// The quote table's instrument set: **the registry, in full** (W-BL6,
/// decided 2026-08-09). Also imported by `screens::trading` for its own
/// WebSocket subscription, so this is the one list both screens quote.
///
/// This used to be a hand-maintained `[&str; 4]` — a 4-of-5 subset that drifted
/// twice. `ETH-USD.X` went missing from it silently, and `SOXL.US` stayed
/// orderable through the ticket with no quote row anywhere. Both were the same
/// bug: a const with no compiled link back to `contracts/registry/`, kept
/// honest only by prose in two files.
///
/// The operator decision is that everything orderable is quotable, so the
/// subset is gone rather than merely annotated. **The equality is now
/// structural** — there is no second list left to disagree with the registry —
/// which is strictly stronger than the runtime notice this replaces, and a
/// sixth instrument reaches both screens with no edit here.
///
/// Ordering is `instrument_choices`'s (sorted by id), so the table is stable
/// across renders and does not depend on YAML ordering.
pub fn instruments() -> Vec<String> {
    crate::order::ticket::instrument_choices()
        .into_iter()
        .map(|c| c.id)
        .collect()
}

/// The instrument the chart shows. Named explicitly rather than taken as
/// `instruments()[0]`: the derived list is sorted by id, so `[0]` would silently
/// re-point the chart at `AAPL.US` today and at whatever sorts first tomorrow.
/// What the chart shows is a product choice, not an artifact of alphabetical
/// order. Pinned by `the_charted_instrument_is_a_real_registry_id`.
pub const CHARTED_INSTRUMENT: &str = "BTC-USD.X";

/// The line the table renders when the registry yields nothing at all.
///
/// `instrument_choices` returns an empty `Vec` when `Registry::load_default`
/// fails, and an empty table would render as a bare header — indistinguishable
/// from "no quotes have arrived yet", which is this repo's recurring
/// looks-fine-does-nothing shape. Naming it costs one line.
pub const EMPTY_REGISTRY_NOTICE: &str =
    "No instruments could be read from the registry, so no quotes can be shown. \
     This is a deployment fault, not an empty market.";

/// How much history the chart requests, ending at "now".
const HISTORY_HOURS: i64 = 6;
const NS_PER_HOUR: i64 = 3_600_000_000_000;
const NS_PER_SEC: i64 = 1_000_000_000;

/// Chart timeframes (gap #63): (label, minutes per candle, hours of history).
/// Only 1m bars are stored, so wider candles are rolled up here from 1m;
/// each window is sized to stay under the bars proxy's 5000-bar cap.
pub const TIMEFRAMES: [(&str, i64, i64); 4] = [
    ("1m", 1, HISTORY_HOURS),
    ("5m", 5, 24),
    ("15m", 15, 48),
    ("1h", 60, 80),
];

/// Roll 1m candles up into `minutes`-wide candles, aligned to the epoch.
/// Input must be ascending by time (as `fetch_bars` returns it); output is too.
pub fn roll_up(candles: &[Candle], minutes: i64) -> Vec<Candle> {
    if minutes <= 1 {
        return candles.to_vec();
    }
    let width = minutes * 60 * NS_PER_SEC;
    let mut out: Vec<Candle> = Vec::new();
    for c in candles {
        let bucket = c.ts_ns.div_euclid(width) * width;
        match out.last_mut() {
            Some(last) if last.ts_ns == bucket => {
                last.high = last.high.max(c.high);
                last.low = last.low.min(c.low);
                last.close = c.close;
            }
            _ => out.push(Candle {
                ts_ns: bucket,
                ..c.clone()
            }),
        }
    }
    out
}

/// "0.4s", "41s", "3m 05s", "2h 10m": how old a timestamp is.
pub fn age_label(age_ns: i64) -> String {
    let age_ns = age_ns.max(0);
    let secs = age_ns / NS_PER_SEC;
    if secs < 10 {
        format!("{:.1}s", age_ns as f64 / NS_PER_SEC as f64)
    } else if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else {
        format!("{}h {:02}m", secs / 3_600, (secs % 3_600) / 60)
    }
}

/// A quote older than this is shown amber. Display only: the order gate's own
/// limit is core-api's, and this does not mirror it.
pub const STALE_QUOTE_NS: i64 = 30 * NS_PER_SEC;
/// A last 1m bar older than this means the bar pipeline (which bots trade
/// from) has stalled, even while quote-built live candles keep moving (gap #58).
pub const STALE_BAR_NS: i64 = 3 * 60 * NS_PER_SEC;

/// Where US-equity trading sits right now (ET). Holidays are not known here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EquityTape {
    /// Weekdays 09:30–16:00.
    Regular,
    /// Weekdays 04:00–09:30 and 16:00–20:00: the SIP tape is open and bars
    /// arrive (an extended-session bot trades on them), but thin names can
    /// go minutes without a trade.
    Extended,
    /// Overnight and weekends. From 2026-12-06 the SIP carries a night
    /// session (21:00–04:00 ET, Sunday to Thursday evenings), so bars can
    /// arrive here, but trading is thin and a quiet feed is not judged
    /// stale.
    Closed,
}

pub fn equity_tape(ts_ns: i64) -> EquityTape {
    let (weekday, minutes) = crate::components::ui::eastern_weekday_minutes(ts_ns);
    if !(1..=5).contains(&weekday) || !(4 * 60..20 * 60).contains(&minutes) {
        EquityTape::Closed
    } else if (9 * 60 + 30..16 * 60).contains(&minutes) {
        EquityTape::Regular
    } else {
        EquityTape::Extended
    }
}

/// The tape one feed sees. IEX trades only 08:00–17:00 ET, so before and
/// after that the IEX feed is closed while the SIP tape is extended.
pub fn equity_tape_on(ts_ns: i64, iex: bool) -> EquityTape {
    let tape = equity_tape(ts_ns);
    if iex && tape == EquityTape::Extended {
        let (_, minutes) = crate::components::ui::eastern_weekday_minutes(ts_ns);
        if !(8 * 60..17 * 60).contains(&minutes) {
            return EquityTape::Closed;
        }
    }
    tape
}

/// How the closed tape is named for one feed.
pub fn closed_label(ts_ns: i64, iex: bool) -> &'static str {
    if iex && equity_tape(ts_ns) == EquityTape::Extended {
        "IEX closed (it trades 08:00–17:00 ET)"
    } else {
        "market closed"
    }
}

/// How old a last bar may be in the extended session before it reads as a
/// stall rather than a thin stretch of trading.
pub const STALE_BAR_EXTENDED_NS: i64 = 15 * 60 * NS_PER_SEC;

/// The bar-age chip: (tone, text). Market-calendar aware (CLAUDE.md legacy
/// lesson): bars are folded from trades, so an equity has none overnight or
/// at weekends, and an old last bar then is expected. In the extended
/// session bars do arrive and bots trade on them, so a stall still warns,
/// after a longer allowance for thin trading.
pub fn bar_age_chip(
    now: i64,
    last_closed: i64,
    equity: bool,
    iex: bool,
) -> (crate::components::ui::Tone, String) {
    use crate::components::ui::Tone;
    let age = now - last_closed;
    let stale = age > STALE_BAR_NS;
    let tape = if equity {
        Some(equity_tape_on(now, iex))
    } else {
        None
    };
    match (stale, tape) {
        (false, _) => (Tone::Neutral, format!("Last 1m bar {} ago", age_label(age))),
        (true, Some(EquityTape::Closed)) => (
            Tone::Neutral,
            format!(
                "Last 1m bar {} ago · {}",
                age_label(age),
                closed_label(now, iex)
            ),
        ),
        (true, Some(EquityTape::Extended)) if age <= STALE_BAR_EXTENDED_NS => (
            Tone::Neutral,
            format!(
                "Last 1m bar {} ago · thin extended-hours trading",
                age_label(age)
            ),
        ),
        (true, Some(_)) => (
            Tone::Warn,
            format!(
                "Last 1m bar {} ago: bars stalled, unless the market is on holiday",
                age_label(age)
            ),
        ),
        (true, None) => (
            Tone::Warn,
            format!("Last 1m bar {} ago: bars stalled", age_label(age)),
        ),
    }
}

/// (label, tailwind classes) for the market-data feed's connection
/// [`Status`]. Each variant maps to distinct text so the indicator is
/// unambiguous at a glance.
///
/// Labelled "Feed …", never a bare "live": the trading mode badge also says
/// LIVE, and a green "live" pill beside the page title read as "this is the
/// real-money account" (UI review, 2026-10).
pub fn status_label(status: Status) -> (&'static str, &'static str) {
    match status {
        Status::Open => ("Feed connected", "bg-emerald-50 text-emerald-800"),
        Status::Connecting => ("Feed connecting…", "bg-slate-100 text-slate-600"),
        Status::Reconnecting => ("Feed reconnecting…", "bg-amber-100 text-amber-800"),
        Status::SignedOut => (
            "Feed stopped: signed out. Sign in again",
            "bg-red-100 text-red-800",
        ),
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

use crate::components::ui::now_ns;

#[component]
pub fn Dashboard() -> Element {
    let (market, status) = use_live(instruments());

    // Gap #63: the chart used to be fixed to BTC-USD.X, 1m, 6h.
    let mut charted = use_signal(|| CHARTED_INSTRUMENT.to_string());
    let mut timeframe = use_signal(|| 0usize);
    // Refetch once a minute so a new closed bar (and the bar-age below)
    // shows up without a reload.
    let tick = crate::components::ui::use_tick(60_000);

    // `use_resource`, not `use_server_future`: this screen is mounted behind
    // `RequireAuth`, and stacking another suspense point on top hits a
    // Dioxus 0.7.9 fullstack hydration bug (see `crate::auth::RequireAuth`'s
    // doc comment) that leaves the page permanently non-interactive after a
    // fresh load.
    //
    // Tagged with the (instrument, timeframe) it was fetched for: a resource
    // keeps its last value while it refetches, so right after a switch the
    // value is still the previous instrument's bars, and must not be charted
    // under the new heading beside the new instrument's live candle.
    let bars_resource = use_resource(move || async move {
        let _ = tick();
        let tf = timeframe();
        let id = charted();
        let (_, minutes, hours) = TIMEFRAMES[tf];
        let to_ns = now_ns();
        // Floored to the timeframe's width, so the first rolled-up candle is
        // a whole bucket rather than the tail of one.
        let width = minutes * 60 * NS_PER_SEC;
        let from_ns = to_ns.saturating_sub(hours * NS_PER_HOUR).div_euclid(width) * width;
        let bars = api::bars(id.clone(), "1m".to_string(), from_ns, to_ns).await;
        (id, tf, bars)
    });
    let bars_now = move || {
        bars_resource()
            .filter(|(id, tf, _)| *id == charted() && *tf == timeframe())
            .map(|(_, _, bars)| bars)
    };
    let charted_is_equity = move || {
        crate::order::ticket::resolve_choice(
            &crate::order::ticket::instrument_choices(),
            &charted(),
        )
        .is_some_and(|c| c.asset_class == contracts::registry::AssetClass::UsEquity)
    };

    // Fold the charted instrument's latest quote into the still-forming
    // live candle. `live_candle.peek()` (a non-reactive read) keeps this
    // effect's only tracked dependencies on `market` and `charted`, so
    // writing the folded result back doesn't retrigger itself.
    let mut live_candle = use_signal(|| Option::<LiveCandle>::None);
    use_effect(move || {
        let id = charted();
        let snapshot = market();
        if let Some(q) = snapshot.quotes.get(id.as_str()) {
            let prev = live_candle.peek().clone();
            live_candle.set(fold_quote_into_candle(prev, q));
        }
    });

    // Gap #56: one read of feed-handlers' arming report for the card, the
    // quote rows and the chart chip.
    let feeds_tick = crate::components::ui::use_tick(30_000);
    let feeds_res = use_resource(move || async move {
        let _ = feeds_tick();
        api::feeds().await
    });
    let feeds_view = move || feeds_res().map(|r| r.map_err(|_| ()));
    let feeds_report = move || feeds_res().and_then(|r| r.ok());

    let (label, badge_class) = status_label(status());
    let (tf_label, tf_minutes, _) = TIMEFRAMES[timeframe()];

    rsx! {
        div { class: "min-w-0",
            div { class: "mx-auto max-w-6xl p-6",
                div { class: "mb-4 flex items-center gap-3",
                    h1 { class: "text-2xl font-bold tracking-tight text-slate-900", "Dashboard" }
                    span {
                        class: "rounded-full px-3 py-1 text-xs font-semibold {badge_class}",
                        title: "Your browser's connection to the gateway, not a vendor feed.",
                        "{label}"
                    }
                }
                crate::components::system_panel::SystemPanel {}
                AccountPanel {}
                crate::components::feeds::FeedsCard { report: feeds_view() }
                QuotesTable { market, feeds: feeds_report() }
                crate::components::feed_status::FeedStatusPanel { arming: feeds_view() }
                section { class: "mt-6 rounded-xl border border-slate-200 bg-white p-4",
                    div { class: "mb-3 flex flex-wrap items-center gap-3",
                        h2 { class: "text-base font-semibold text-slate-900", "{charted} · {tf_label}" }
                        label { class: "flex items-center gap-1.5 text-xs text-slate-500",
                            "Instrument"
                            select {
                                class: "rounded-md border border-slate-300 bg-white px-2 py-1 font-mono text-xs text-slate-800",
                                value: "{charted}",
                                onchange: move |e| {
                                    live_candle.set(None);
                                    charted.set(e.value());
                                },
                                for id in instruments() {
                                    option { key: "{id}", value: "{id}", "{id}" }
                                }
                            }
                        }
                        div { role: "group", "aria-label": "Timeframe", class: "flex gap-1 rounded-md bg-slate-100 p-0.5",
                            for (i , (l , _ , _)) in TIMEFRAMES.iter().enumerate() {
                                button {
                                    key: "{l}",
                                    r#type: "button",
                                    "aria-pressed": if timeframe() == i { "true" } else { "false" },
                                    class: if timeframe() == i { "min-h-7 rounded bg-white px-2.5 font-mono text-xs font-semibold text-slate-900 shadow-sm" } else { "min-h-7 rounded px-2.5 font-mono text-xs text-slate-600 hover:text-slate-900" },
                                    onclick: move |_| timeframe.set(i),
                                    "{l}"
                                }
                            }
                        }
                        if let Some(note) = crate::components::feeds::bar_feed_note(&charted(), !charted_is_equity(), feeds_report().as_ref()) {
                            span {
                                class: crate::components::ui::chip_class(note.tone),
                                title: "{note.title}",
                                "{note.text}"
                            }
                        } else if let Some(Ok(bars)) = bars_now() {
                            {
                                let last = bars.last().map(|b| b.ts_ns + 60 * NS_PER_SEC);
                                match last {
                                    Some(closed) => {
                                        let iex = crate::components::feeds::equity_tape_is_iex(feeds_report().as_ref());
                                        let (tone, text) = bar_age_chip(now_ns(), closed, charted_is_equity(), iex);
                                        rsx! {
                                            span {
                                                class: crate::components::ui::chip_class(tone),
                                                title: if charted_is_equity() { "Bots trade from closed 1m bars, not from the quote-built live candle" } else { "Bots trade from closed 1m bars, not from the quote-built live candle. Live 1m bars, which bots trade, come only from Alpaca crypto trades; the chart may also show backfilled history." },
                                                "{text}"
                                            }
                                        }
                                    }
                                    None => {
                                        // No bars at all is expected for a stock over a
                                        // weekend; only a warning while it should trade.
                                        let iex = crate::components::feeds::equity_tape_is_iex(feeds_report().as_ref());
                                        let tone = if charted_is_equity() && equity_tape_on(now_ns(), iex) == EquityTape::Closed {
                                            crate::components::ui::Tone::Neutral
                                        } else {
                                            crate::components::ui::Tone::Warn
                                        };
                                        rsx! {
                                            span { class: crate::components::ui::chip_class(tone), "No 1m bars in this window" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    match bars_now() {
                        None => rsx! {
                            div { class: "flex h-80 w-full items-center justify-center rounded-lg border border-slate-200 bg-slate-50 text-slate-500",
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
                            let merged = crate::components::chart::merge_history_and_live(history, live);
                            let candles = roll_up(&merged, tf_minutes);
                            rsx! {
                                CandleChart { candles }
                            }
                        }
                    }
                    p { class: "mt-2 text-xs text-slate-500",
                        "The forming candle is built from live quotes; closed candles are the stored 1m bars."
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

const QUOTE_COL_TITLE: &str = "Crypto venue quotes (Coinbase/Kraken/Binance); equities have none";

/// Why a quote cell is empty, for its `title` (gap #59). Only where the
/// feed report did not already explain the row.
pub fn empty_cell_reason(is_crypto: bool, field: &str) -> &'static str {
    match (is_crypto, field) {
        (false, "mid") => "Equities have no mid here: their feed carries trades only",
        (false, "age") => "Equities have no quote here: their feed carries trades only",
        (false, _) => "Equities have no bid or ask here: their feed carries trades only",
        (true, "mid") => "No global mid yet: it needs two fresh venue quotes",
        (true, "age") => "No crypto quote or mid stored for it yet",
        (true, _) => "No crypto venue quote for it yet",
    }
}

/// Whether a registry id is crypto (its row's feed is the crypto venues).
fn is_crypto_id(id: &str) -> bool {
    crate::order::ticket::resolve_choice(&crate::order::ticket::instrument_choices(), id)
        .is_some_and(|c| c.asset_class == contracts::registry::AssetClass::Crypto)
}

#[component]
fn QuotesTable(
    market: Signal<MarketState>,
    /// Gap #56: `None` while loading or when the report could not be read,
    /// which renders as before.
    feeds: Option<contracts::feeds::FeedsReport>,
) -> Element {
    use crate::components::feeds::{tape_chip, tape_row_feed, RowFeed};
    use crate::components::ui::Tone;
    // Re-render every few seconds so a quote that STOPS updating visibly
    // ages; otherwise only a new quote re-renders the row (gap #57).
    let tick = crate::components::ui::use_tick(5_000);
    let _ = tick();
    let quotes = market();
    let rows = instruments();
    let now = now_ns();
    rsx! {
        section { class: "mt-6 overflow-x-auto rounded-xl border border-slate-200 bg-white",
            table { class: "min-w-full text-left text-[13px]",
                thead { class: "bg-slate-100 text-xs text-slate-500",
                    tr {
                        th { class: "px-4 py-2 font-medium", scope: "col", "Instrument" }
                        th { class: "px-3 py-2 text-right font-medium", scope: "col", title: QUOTE_COL_TITLE, "Bid size" }
                        th { class: "px-3 py-2 text-right font-medium", scope: "col", title: QUOTE_COL_TITLE, "Bid" }
                        th { class: "px-3 py-2 text-right font-medium", scope: "col", title: QUOTE_COL_TITLE, "Ask" }
                        th { class: "px-3 py-2 text-right font-medium", scope: "col", title: QUOTE_COL_TITLE, "Ask size" }
                        th { class: "px-3 py-2 text-right font-medium", scope: "col", title: "Crypto global mid; equities have none", "Mid" }
                        th { class: "px-4 py-2 text-right font-medium", scope: "col", title: "Newest quote or mid", "Age" }
                    }
                }
                tbody { class: "divide-y divide-slate-200",
                    for instrument in rows.iter() {
                        {
                            let crypto_row = is_crypto_id(instrument);
                            let feed = tape_row_feed(instrument, crypto_row, feeds.as_ref());
                            // (chip tone, chip, chip title, title of a price cell still showing a cached value)
                            let off = match &feed {
                                RowFeed::NotArmed { flag } => Some((Tone::Neutral, "NOT ARMED".to_string(), format!("No quote feed armed for it ({flag}); any price shown is the last cached quote"), "last cached quote; feed not armed")),
                                RowFeed::CryptoNoUsdTouch => Some((Tone::Neutral, "NO USD TOUCH".to_string(), "Only Binance is armed for it, and Binance never reaches the USD bid/ask (CRYPTO_VENUES); any price shown is the last cached quote".to_string(), "last cached quote; no USD-touch venue armed")),
                                RowFeed::Stopped => Some((Tone::Bad, "STOPPED".to_string(), "Its quote feed was armed and has stopped: a fault, not configuration. Any price shown is the last cached quote, as old as its age.".to_string(), "last cached quote; its feed stopped")),
                                _ => None,
                            };
                            let off_cell = off.as_ref().map(|o| o.3).unwrap_or("");
                            let row = quotes.quotes.get(instrument.as_str());
                            let bid = price_cell(row.map(|q| q.bid_px.as_str()));
                            let ask = price_cell(row.map(|q| q.ask_px.as_str()));
                            let bid_sz = price_cell(row.map(|q| q.bid_sz.as_str()));
                            let ask_sz = price_cell(row.map(|q| q.ask_sz.as_str()));
                            let mid = price_cell(row.map(|q| q.mid.as_str()));
                            // Below the quorum no mid is computed, but the last one
                            // stays cached: shown greyed, never as a live price.
                            // With no arming report, a crypto mid may be cached too:
                            // it is never shown as live while that is unknown.
                            let no_quorum = matches!(feed, RowFeed::CryptoNoMid { .. });
                            let report_unknown = crypto_row && feed == RowFeed::Unknown && mid != "—";
                            let venue_stopped = matches!(feed, RowFeed::CryptoNoMid { venue_stopped: true });
                            let mid_title = match &feed {
                                RowFeed::CryptoNoMid { .. } if mid != "—" => "last cached mid, from before the venue quorum was lost: no mid is being computed (it needs 2 venues)",
                                RowFeed::Unknown if report_unknown => "feed status unknown: this may be a cached mid",
                                RowFeed::CryptoNoMid { venue_stopped: true } => "no mid: it needs 2 venues, and an armed venue has stopped",
                                RowFeed::CryptoNoMid { venue_stopped: false } => "needs 2 venues (CRYPTO_VENUES)",
                                _ if off.is_some() && mid != "—" => off_cell,
                                _ if off.is_none() && mid == "—" => empty_cell_reason(crypto_row, "mid"),
                                _ => "",
                            };
                            let (age, stale) = match row.map(|q| q.ts_ns).filter(|t| *t > 0) {
                                Some(t) => (age_label(now - t), now - t > STALE_QUOTE_NS),
                                None => ("—".to_string(), false),
                            };
                            rsx! {
                                tr { key: "{instrument}",
                                    th { class: "px-4 py-2 text-left font-mono font-semibold text-slate-900", scope: "row", "{instrument}" }
                                    td { class: "px-3 py-2 text-right font-mono text-slate-500", "{bid_sz}" }
                                    td { class: if off.is_some() || (venue_stopped && stale) { "px-3 py-2 text-right font-mono text-slate-400" } else { "px-3 py-2 text-right font-mono" },
                                        title: if off.is_some() && bid != "—" { off_cell } else if off.is_none() && bid == "—" { empty_cell_reason(crypto_row, "bid") } else { "" },
                                        "{bid}"
                                    }
                                    td { class: if off.is_some() || (venue_stopped && stale) { "px-3 py-2 text-right font-mono text-slate-400" } else { "px-3 py-2 text-right font-mono" },
                                        title: if off.is_some() && ask != "—" { off_cell } else if off.is_none() && ask == "—" { empty_cell_reason(crypto_row, "ask") } else { "" },
                                        "{ask}"
                                    }
                                    td { class: "px-3 py-2 text-right font-mono text-slate-500", "{ask_sz}" }
                                    td { class: if off.is_some() || no_quorum || report_unknown { "px-3 py-2 text-right font-mono text-slate-400" } else { "px-3 py-2 text-right font-mono" },
                                        title: "{mid_title}",
                                        "{mid}"
                                    }
                                    if let Some((tone, chip, title, _)) = off.clone() {
                                        td { class: "px-4 py-2 text-right",
                                            span { class: crate::components::ui::chip_class(tone), title: "{title}", "{chip}" }
                                            // A stopped feed keeps the age of what is still shown.
                                            if tone == Tone::Bad && age != "—" {
                                                span { class: "ml-2 font-mono font-semibold text-amber-800", title: "Age of the last cached quote", "{age}" }
                                            }
                                        }
                                    } else if venue_stopped {
                                        td { class: "px-4 py-2 text-right",
                                            span { class: crate::components::ui::chip_class(Tone::Bad), title: "An armed quote venue for it has stopped, so no mid is computed: a fault, not configuration. The bid and ask are the newest venue quote held, from whichever venue sent it last; its age is beside this chip.", "VENUE STOPPED" }
                                            span { class: if stale { "ml-2 font-mono font-semibold text-amber-800" } else { "ml-2 font-mono text-slate-500" }, title: "Newest quote", "{age}" }
                                        }
                                    } else {
                                        td { class: if stale { "px-4 py-2 text-right font-mono font-semibold text-amber-800" } else { "px-4 py-2 text-right font-mono text-slate-500" },
                                            title: if stale { "No new quote for a while" } else if age == "—" { empty_cell_reason(crypto_row, "age") } else { "" },
                                            "{age}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if rows.is_empty() {
                p { class: "px-4 py-2 text-xs text-red-700", role: "note", "{EMPTY_REGISTRY_NOTICE}" }
            }
            p { class: "border-t border-slate-200 px-4 py-2 text-xs text-slate-500",
                "Equities stream trades only, so their bid and ask stay empty here; the order gate reads equity quotes from the broker directly."
                if let Some(RowFeed::EquityTradesOnly { tape: Some(t) }) = rows.iter().find(|i| !is_crypto_id(i)).map(|i| tape_row_feed(i, false, feeds.as_ref())) {
                    " Equity trade feed: {tape_chip(&t).1}."
                }
            }
            if !rows.is_empty() && rows.iter().filter(|i| is_crypto_id(i)).all(|i| matches!(tape_row_feed(i, true, feeds.as_ref()), RowFeed::NotArmed { .. })) && rows.iter().any(|i| is_crypto_id(i)) {
                p { class: "px-4 pb-2 text-xs text-slate-500", role: "note",
                    "No crypto quote feed is armed on this deployment (CRYPTO_VENUES), so crypto rows stay empty. This is configuration, not a quiet market."
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_cells_say_why() {
        assert!(empty_cell_reason(false, "bid").contains("trades only"));
        assert!(empty_cell_reason(true, "mid").contains("two fresh venue"));
        assert_ne!(
            empty_cell_reason(true, "age"),
            empty_cell_reason(false, "age")
        );
    }

    #[test]
    fn an_old_equity_bar_outside_trading_hours_is_not_a_stall() {
        use crate::components::ui::Tone;
        // Tue 2026-10-06 21:30 ET (EDT) = 2026-10-07 01:30 UTC.
        let evening = 1_791_336_600_000_000_000_i64;
        let last = evening - 90 * 60 * NS_PER_SEC;
        let (tone, text) = bar_age_chip(evening, last, true, false);
        assert_eq!(tone, Tone::Neutral);
        assert!(text.contains("market closed"), "{text}");
        // Crypto has no session: the same gap is a stall.
        assert_eq!(bar_age_chip(evening, last, false, false).0, Tone::Warn);
        // Tue 2026-10-06 11:41 ET is in the session: a stall for a stock too.
        let midday = 1_791_301_267_000_000_000_i64;
        assert_eq!(
            bar_age_chip(midday, midday - 10 * 60 * NS_PER_SEC, true, false).0,
            Tone::Warn
        );
        // Fresh is neutral everywhere.
        assert_eq!(
            bar_age_chip(midday, midday - 30 * NS_PER_SEC, true, false).0,
            Tone::Neutral
        );
        // Second-round review: 06:00 ET is the extended session, where SIP
        // bars arrive and extended bots trade on them. A thin few minutes is
        // quiet; a 40-minute gap is a stall.
        let six_am = midday - (5 * 3_600 + 41 * 60 + 7) * NS_PER_SEC;
        assert_eq!(equity_tape(six_am), EquityTape::Extended);
        assert_eq!(
            bar_age_chip(six_am, six_am - 5 * 60 * NS_PER_SEC, true, false).0,
            Tone::Neutral
        );
        assert_eq!(
            bar_age_chip(six_am, six_am - 40 * 60 * NS_PER_SEC, true, false).0,
            Tone::Warn
        );
        // IEX has no prints before 08:00 or after 17:00 ET: a 12-hour-old
        // IEX bar at 06:00 is the tape being shut, not a stall.
        let (tone, text) = bar_age_chip(six_am, six_am - 12 * 3_600 * NS_PER_SEC, true, true);
        assert_eq!(tone, Tone::Neutral, "{text}");
        assert!(text.contains("IEX closed"), "{text}");
        // ...but inside IEX's own hours a stall still warns.
        assert_eq!(
            bar_age_chip(midday, midday - 10 * 60 * NS_PER_SEC, true, true).0,
            Tone::Warn
        );
        // 17:30 ET is SIP after-hours and IEX closed.
        let five_thirty = midday + (5 * 3_600 + 49 * 60) * NS_PER_SEC;
        assert_eq!(equity_tape(five_thirty), EquityTape::Extended);
        assert_eq!(equity_tape_on(five_thirty, true), EquityTape::Closed);
        assert_eq!(equity_tape_on(five_thirty, false), EquityTape::Extended);
    }

    #[test]
    fn the_equity_tape_is_regular_extended_or_closed() {
        // Tue 2026-10-06 11:41 ET.
        assert_eq!(equity_tape(1_791_301_267_000_000_000), EquityTape::Regular);
        // Same Tuesday 21:30 ET.
        assert_eq!(equity_tape(1_791_336_600_000_000_000), EquityTape::Closed);
        // Sat 2026-10-10 11:41 ET.
        assert_eq!(
            equity_tape(1_791_301_267_000_000_000 + 4 * 86_400 * NS_PER_SEC),
            EquityTape::Closed
        );
    }

    fn c(ts_min: i64, o: f64, h: f64, l: f64, cl: f64) -> Candle {
        Candle {
            ts_ns: ts_min * 60 * NS_PER_SEC,
            open: o,
            high: h,
            low: l,
            close: cl,
        }
    }

    #[test]
    fn roll_up_merges_one_minute_candles_into_aligned_buckets() {
        let ones = vec![
            c(0, 10.0, 11.0, 9.0, 10.5),
            c(1, 10.5, 12.0, 10.0, 11.0),
            c(5, 11.0, 11.5, 10.8, 11.2),
        ];
        let fives = roll_up(&ones, 5);
        assert_eq!(fives.len(), 2);
        assert_eq!(fives[0], c(0, 10.0, 12.0, 9.0, 11.0));
        assert_eq!(fives[1].ts_ns, 5 * 60 * NS_PER_SEC);
        assert_eq!(roll_up(&ones, 1), ones);
    }

    #[test]
    fn ages_read_at_a_glance() {
        assert_eq!(age_label(400_000_000), "0.4s");
        assert_eq!(age_label(41 * NS_PER_SEC), "41s");
        assert_eq!(age_label(185 * NS_PER_SEC), "3m 05s");
        assert_eq!(age_label(7_800 * NS_PER_SEC), "2h 10m");
        assert_eq!(age_label(-5), "0.0s");
    }

    /// W-BL6, decided 2026-08-09: the quote table EQUALS the registry.
    ///
    /// Set equality both ways, deliberately. A subset assertion is what this
    /// file had before, and it is exactly what let `SOXL.US` stay orderable
    /// with no quote row: every id shown was real, so the test passed while
    /// the table was incomplete. The reverse direction is the one that had
    /// been missing.
    #[test]
    fn the_quote_table_equals_the_registry() {
        let registry: std::collections::BTreeSet<String> =
            crate::order::ticket::instrument_choices()
                .into_iter()
                .map(|c| c.id)
                .collect();
        let shown: std::collections::BTreeSet<String> = instruments().into_iter().collect();

        assert_eq!(
            shown, registry,
            "the quote table and the order ticket must offer the same instruments"
        );
        // Anchor the abstract equality to the two ids that actually drifted,
        // so a future reader can see what this is protecting rather than only
        // that two computed sets agree.
        assert!(
            shown.contains("SOXL.US"),
            "SOXL.US drifted out once: {shown:?}"
        );
        assert!(
            shown.contains("ETH-USD.X"),
            "ETH-USD.X drifted out once: {shown:?}"
        );
    }

    /// The list is DERIVED, never transcribed. Equality with the registry is
    /// only worth something if it cannot be satisfied by a hand-maintained
    /// copy that happens to match today — that copy is precisely what drifted
    /// twice. Nothing here may be a literal.
    #[test]
    fn the_list_is_derived_rather_than_transcribed() {
        // Non-empty, so the equality test above cannot pass vacuously if the
        // registry ever fails to load.
        assert!(
            instruments().len() >= 5,
            "the registry has at least five instruments; got {:?}",
            instruments()
        );
        // Sorted by id, which is `instrument_choices`'s ordering rather than
        // the YAML's. A transcribed list would preserve YAML order (AAPL, SPY,
        // SOXL, BTC, ETH) and fail here.
        let ids = instruments();
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids, sorted, "the table must render in the derived order");
    }

    /// An empty table must SAY it is empty. `instrument_choices` returns an
    /// empty `Vec` when the registry cannot be parsed, and a bare header reads
    /// as "no quotes yet" rather than "this deployment is broken".
    #[test]
    fn an_empty_registry_has_operator_facing_copy() {
        assert!(EMPTY_REGISTRY_NOTICE.contains("registry"));
        assert!(
            EMPTY_REGISTRY_NOTICE.contains("not an empty market"),
            "the copy must separate a deployment fault from a quiet market"
        );
    }

    /// The chart's instrument is a product choice, not `instruments()[0]`.
    /// It still has to be an id the registry actually offers, or the chart
    /// requests bars for something core-api cannot resolve.
    #[test]
    fn the_charted_instrument_is_a_real_registry_id() {
        assert!(
            instruments().contains(&CHARTED_INSTRUMENT.to_string()),
            "{CHARTED_INSTRUMENT} is charted but not in the registry"
        );
    }

    #[test]
    fn status_variants_map_to_distinct_labels() {
        let (open_label, _) = status_label(Status::Open);
        let (connecting_label, _) = status_label(Status::Connecting);
        let (reconnecting_label, _) = status_label(Status::Reconnecting);

        assert_eq!(open_label, "Feed connected");
        assert!(!open_label.eq_ignore_ascii_case("live"));
        assert_eq!(connecting_label, "Feed connecting…");
        assert_eq!(reconnecting_label, "Feed reconnecting…");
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

    // `eth_usd_is_in_the_instrument_set` and `instruments_is_a_subset_of_the_
    // registry` lived here until 2026-08-09. Both are subsumed by
    // `the_quote_table_equals_the_registry`: the subset direction is one half
    // of the equality, and a named-id spot check is now an assertion inside
    // it. Removed rather than kept, because a subset test sitting beside an
    // equality test invites someone to satisfy the weaker one.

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
