//! **Market-data feeds, as stored** (gap #59): what each feed actually
//! landed in the market-data store recently (feed -> bus -> consolidator ->
//! Timescale), from `GET /marketdata/feeds`, set against what feed-handlers
//! says it armed (`GET /feeds`, gap #56).
//!
//! Deployment-wide, not account data. A feed that is off on purpose is a
//! neutral fact with the setting named; an armed feed with nothing stored
//! is a warning; an unknown arming report lists only what was stored and
//! says it cannot list what is missing. Ages run on the server's clock.

use std::collections::BTreeMap;

use contracts::feeds::{kind, name, FeedsReport, MID_QUORUM};
use dioxus::prelude::*;

use crate::api::{FeedRowView, FeedStatusView};
use crate::components::ui::{chip_class, Tone, MICRO_LABEL};
use crate::screens::dashboard::{
    age_label, closed_label, equity_tape_on, EquityTape, STALE_BAR_EXTENDED_NS, STALE_BAR_NS,
};

const NS: i64 = 1_000_000_000;
/// Quotes and the mid tick continuously while their feed lives.
const STALE_TICK_NS: i64 = 60 * NS;

pub const COPY_ERROR: &str =
    "Could not read feed state from the market-data store. This does not mean the feeds are down.";
/// The empty state, from the read's own window and bar lookback.
pub fn copy_empty(window_secs: u64, bar_lookback_secs: u64) -> String {
    format!(
        "Nothing stored in the last {}, and no live-built 1m bar in {}.",
        span_text(window_secs),
        span_text(bar_lookback_secs)
    )
}

/// A configured span, at the largest whole unit that divides it.
fn span_text(secs: u64) -> String {
    match secs {
        s if s >= 86_400 && s % 86_400 == 0 => match s / 86_400 {
            1 => "1 day".into(),
            d => format!("{d} days"),
        },
        s if s >= 3_600 && s % 3_600 == 0 => format!("{}h", s / 3_600),
        s if s >= 60 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}
pub const COPY_ARMING_UNKNOWN: &str =
    "Which feeds are armed is unknown; missing feeds cannot be listed.";
pub const SUBTITLE: &str = "Deployment-wide, as stored (feed → bus → consolidator → Timescale).";

/// `(name, role)` for a stored stream.
pub fn feed_label(stream: &str, source: Option<&str>) -> (String, String) {
    match (stream, source) {
        ("trades", Some("ALPACA_SIP")) => (
            "Equity trades · Alpaca SIP".into(),
            "Builds equity 1m bars; no bid, ask or mid.".into(),
        ),
        ("trades", Some("ALPACA_IEX")) => (
            "Equity trades · Alpaca IEX".into(),
            "Builds equity 1m bars; no bid, ask or mid. One exchange, not the full tape.".into(),
        ),
        ("trades", Some("ALPACA_CRYPTO")) => (
            "Crypto trades · Alpaca".into(),
            "The only input to live crypto 1m bars, which bots trade.".into(),
        ),
        ("quotes", Some("BINANCE")) => (
            "Crypto quotes · Binance".into(),
            "An input to the global mid only: not a USD touch, so never the bid or ask.".into(),
        ),
        ("quotes", Some(v @ ("COINBASE" | "KRAKEN"))) => (
            format!("Crypto quotes · {}", title_case(v)),
            "Bid/ask, and an input to the global mid.".into(),
        ),
        ("crypto_mid", _) => (
            "Crypto global mid · consolidator".into(),
            "The Mid column.".into(),
        ),
        (s, Some(src)) => (format!("{s} · {src}"), String::new()),
        (s, None) => (s.to_string(), String::new()),
    }
}

fn title_case(s: &str) -> String {
    let lower = s.to_lowercase();
    let mut c = lower.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// `(tone, text)` for one stored row's age, on the server's clock.
pub fn feed_tone(stream: &str, source: Option<&str>, age_ns: i64, as_of_ns: i64) -> (Tone, String) {
    let ago = format!("last {} ago", age_label(age_ns));
    let equity = stream == "trades" && matches!(source, Some("ALPACA_SIP" | "ALPACA_IEX"));
    if equity {
        let iex = source == Some("ALPACA_IEX");
        return match equity_tape_on(as_of_ns, iex) {
            EquityTape::Closed => (
                Tone::Neutral,
                format!("{ago} · {}", closed_label(as_of_ns, iex)),
            ),
            EquityTape::Extended if age_ns > STALE_BAR_EXTENDED_NS => {
                (Tone::Warn, format!("{ago}: stalled"))
            }
            EquityTape::Extended => (Tone::Neutral, ago),
            EquityTape::Regular if age_ns > STALE_BAR_NS => (
                Tone::Warn,
                format!("{ago}: stalled, unless the market is on holiday"),
            ),
            EquityTape::Regular => (Tone::Neutral, ago),
        };
    }
    let limit = if stream == "trades" {
        STALE_BAR_NS
    } else {
        STALE_TICK_NS
    };
    if age_ns > limit {
        (Tone::Warn, format!("{ago}: stalled"))
    } else {
        (Tone::Neutral, ago)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FeedLine {
    pub instrument_id: String,
    pub tone: Tone,
    pub text: String,
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FeedGroup {
    pub name: String,
    pub role: String,
    /// Off in this deployment, and why (neutral).
    pub off: Option<String>,
    pub lines: Vec<FeedLine>,
}

fn newest(r: &FeedRowView) -> Option<i64> {
    [
        r.last_recv_ns,
        r.last_event_ns,
        r.last_bar_open_ns.map(|o| o + 60 * NS),
    ]
    .into_iter()
    .flatten()
    .max()
}

type Key = (String, Option<String>);

/// The expected (stream, source) -> instruments, and the groups that are
/// off on purpose, from the arming report.
fn expected(arming: &FeedsReport) -> (BTreeMap<Key, Vec<String>>, Vec<FeedGroup>) {
    let mut want: BTreeMap<Key, Vec<String>> = BTreeMap::new();
    let mut off = Vec::new();
    let off_group = |stream: &str, source: Option<&str>, why: String| {
        let (name, role) = feed_label(stream, source);
        FeedGroup {
            name,
            role,
            off: Some(why),
            lines: Vec::new(),
        }
    };
    for f in &arming.feeds {
        let why = || {
            format!(
                "Off in this deployment ({})",
                crate::components::feeds::reason_line(f)
            )
        };
        match (f.name.as_str(), f.armed) {
            (name::ALPACA_EQUITIES, true) => {
                let src = if f.tape.as_deref() == Some("iex") {
                    "ALPACA_IEX"
                } else {
                    "ALPACA_SIP"
                };
                want.insert(
                    ("trades".into(), Some(src.into())),
                    f.instrument_ids.clone(),
                );
            }
            // A disarmed feed reports no tape, so the group names none.
            (name::ALPACA_EQUITIES, false) => off.push(FeedGroup {
                name: "Equity trades · Alpaca".into(),
                role: "Builds equity 1m bars; no bid, ask or mid.".into(),
                off: Some(format!("{}: equity 1m bars do not form", why())),
                lines: Vec::new(),
            }),
            (name::ALPACA_CRYPTO_TRADES, true) => {
                want.insert(
                    ("trades".into(), Some("ALPACA_CRYPTO".into())),
                    f.instrument_ids.clone(),
                );
            }
            (name::ALPACA_CRYPTO_TRADES, false) => off.push(off_group(
                "trades",
                Some("ALPACA_CRYPTO"),
                format!("{}: live crypto 1m bars do not form", why()),
            )),
            (v @ (name::COINBASE | name::KRAKEN | name::BINANCE), true)
                if f.kind == kind::CRYPTO_QUOTES =>
            {
                want.insert(
                    ("quotes".into(), Some(v.to_uppercase())),
                    f.instrument_ids.clone(),
                );
            }
            (name::CRYPTO_VENUES, false) => off.push(FeedGroup {
                name: "Crypto quotes".into(),
                role: "Bid/ask and the global mid.".into(),
                off: Some(format!("{}: crypto rows stay empty", why())),
                lines: Vec::new(),
            }),
            _ => {}
        }
    }
    // A mid is expected where enough armed venues carry the pair.
    let mut venues_per_pair: BTreeMap<String, usize> = BTreeMap::new();
    for ((stream, _), ids) in &want {
        if stream == "quotes" {
            for id in ids {
                *venues_per_pair.entry(id.clone()).or_default() += 1;
            }
        }
    }
    let mids: Vec<String> = venues_per_pair
        .into_iter()
        .filter(|(_, n)| *n >= MID_QUORUM)
        .map(|(id, _)| id)
        .collect();
    if !mids.is_empty() {
        want.insert(("crypto_mid".into(), None), mids);
    }
    (want, off)
}

pub fn feed_groups(view: &FeedStatusView, arming: Option<&FeedsReport>) -> Vec<FeedGroup> {
    let mut stored: BTreeMap<Key, Vec<&FeedRowView>> = BTreeMap::new();
    for r in &view.rows {
        stored
            .entry((r.stream.clone(), r.source.clone()))
            .or_default()
            .push(r);
    }
    let window = format!("none stored in {}m", (view.window_secs / 60).max(1));
    let line = |r: &FeedRowView| {
        let (tone, text) = match newest(r) {
            Some(t) => feed_tone(
                &r.stream,
                r.source.as_deref(),
                view.as_of_ns - t,
                view.as_of_ns,
            ),
            None => (Tone::Warn, window.clone()),
        };
        FeedLine {
            instrument_id: r.instrument_id.clone(),
            tone,
            text,
            count: r.count_in_window,
        }
    };
    let mut out = Vec::new();
    let (want, off) = match arming {
        Some(a) => expected(a),
        None => (BTreeMap::new(), Vec::new()),
    };
    for (key, ids) in &want {
        let rows = stored.remove(key).unwrap_or_default();
        let (name, role) = feed_label(&key.0, key.1.as_deref());
        let mut lines: Vec<FeedLine> = ids
            .iter()
            .map(|id| match rows.iter().find(|r| &r.instrument_id == id) {
                Some(r) => line(r),
                None => FeedLine {
                    instrument_id: id.clone(),
                    tone: Tone::Warn,
                    text: window.clone(),
                    count: 0,
                },
            })
            .collect();
        // Stored instruments the report did not list still show.
        for r in rows.iter().filter(|r| !ids.contains(&r.instrument_id)) {
            lines.push(line(r));
        }
        out.push(FeedGroup {
            name,
            role,
            off: None,
            lines,
        });
    }
    // Stored, but not expected (an old tape after a switch, replay, synth,
    // or an unknown arming report): shown neutrally under its raw label. With
    // a known arming report its age is not judged either: an IEX row after a
    // switch to SIP is a retired tape, not a stalled one (BACKLOG F-25).
    for ((stream, source), rows) in stored {
        let (name, role) = feed_label(&stream, source.as_deref());
        out.push(FeedGroup {
            name,
            role,
            off: None,
            lines: rows
                .into_iter()
                .map(|r| {
                    let mut l = line(r);
                    if arming.is_some() {
                        l.tone = Tone::Neutral;
                        if let Some(t) = newest(r) {
                            l.text = format!(
                                "last {} ago · not armed in this deployment",
                                age_label(view.as_of_ns - t)
                            );
                        }
                    }
                    l
                })
                .collect(),
        });
    }
    out.extend(off);
    out
}

#[component]
pub fn FeedTable(groups: Vec<FeedGroup>) -> Element {
    rsx! {
        ul { class: "divide-y divide-slate-100 text-sm",
            for (i , g) in groups.iter().enumerate() {
                li { key: "{i}", class: "py-2",
                    div { class: "flex flex-wrap items-baseline gap-x-3",
                        span { class: "font-medium text-slate-800", "{g.name}" }
                        span { class: "text-xs text-slate-500", "{g.role}" }
                    }
                    if let Some(off) = &g.off {
                        p { class: "mt-0.5 text-xs text-slate-500", "{off}" }
                    }
                    ul { class: "mt-1 flex flex-wrap gap-x-4 gap-y-1",
                        for l in g.lines.iter() {
                            li { key: "{l.instrument_id}", class: "flex items-baseline gap-2 text-xs",
                                span { class: "font-mono text-slate-700", "{l.instrument_id}" }
                                span { class: chip_class(l.tone), "{l.text}" }
                                if l.count > 0 {
                                    span { class: "text-slate-500", "{l.count} in window" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Mounted after the quotes table; the arming report is the dashboard's
/// own `/feeds` read, never fetched again here.
#[component]
pub fn FeedStatusPanel(arming: Option<Result<FeedsReport, ()>>) -> Element {
    let tick = crate::components::ui::use_tick(30_000);
    let res = use_resource(move || async move {
        let _ = tick();
        crate::api::feed_status().await
    });
    let report = match &arming {
        Some(Ok(r)) => Some(r.clone()),
        _ => None,
    };
    let arming_known = matches!(arming, Some(Ok(_)));
    rsx! {
        section { class: "mt-6 rounded-xl border border-slate-200 bg-white p-4",
            div { class: "mb-2 flex flex-wrap items-baseline gap-3",
                h2 { class: "text-base font-semibold text-slate-900", "Market-data feeds" }
                span { class: MICRO_LABEL, "{SUBTITLE}" }
            }
            match res() {
                None => rsx! { p { class: "text-sm text-slate-500", "Reading stored feed state…" } },
                Some(Err(_)) => rsx! {
                    p { class: "text-sm text-amber-800", role: "status", "{COPY_ERROR}" }
                },
                Some(Ok(view)) => {
                    let groups = feed_groups(&view, report.as_ref());
                    rsx! {
                        if view.rows.is_empty() && groups.iter().all(|g| g.off.is_some()) {
                            p { class: "text-sm text-slate-600", {copy_empty(view.window_secs, view.bar_lookback_secs)} }
                        }
                        FeedTable { groups }
                        if !arming_known {
                            p { class: "mt-2 text-xs text-slate-500", "{COPY_ARMING_UNKNOWN}" }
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
    use contracts::feeds::{flag, reason, FeedStatus};

    /// Dashboard test instants: Tue 2026-10-06 21:30 ET (closed) and 11:41
    /// ET (regular).
    const CLOSED: i64 = 1_791_336_600_000_000_000;
    const REGULAR: i64 = 1_791_301_267_000_000_000;

    fn row(stream: &str, source: Option<&str>, id: &str, recv: Option<i64>) -> FeedRowView {
        FeedRowView {
            stream: stream.into(),
            source: source.map(str::to_string),
            instrument_id: id.into(),
            count_in_window: if recv.is_some() { 3 } else { 0 },
            last_event_ns: recv,
            last_recv_ns: recv,
            last_bar_open_ns: None,
        }
    }

    fn view(as_of: i64, rows: Vec<FeedRowView>) -> FeedStatusView {
        FeedStatusView {
            as_of_ns: as_of,
            window_secs: 900,
            bar_lookback_secs: 345_600,
            rows,
        }
    }

    fn devbox() -> FeedsReport {
        FeedsReport {
            generated_at_ns: 1,
            started_at_ns: 1,
            feeds: vec![
                FeedStatus {
                    tape: Some("iex".into()),
                    ..FeedStatus::armed(
                        name::ALPACA_EQUITIES,
                        kind::EQUITY_TRADES,
                        vec!["AAPL.US".into()],
                    )
                },
                FeedStatus::disarmed(
                    name::CRYPTO_VENUES,
                    kind::CRYPTO_QUOTES,
                    reason::FLAG_OFF,
                    Some(flag::CRYPTO_VENUES),
                ),
                FeedStatus::disarmed(
                    name::ALPACA_CRYPTO_TRADES,
                    kind::CRYPTO_TRADES,
                    reason::FLAG_OFF,
                    Some(flag::ALPACA_CRYPTO_ENABLED),
                ),
            ],
        }
    }

    fn local() -> FeedsReport {
        let ids = vec!["BTC-USD.X".to_string()];
        FeedsReport {
            generated_at_ns: 1,
            started_at_ns: 1,
            feeds: vec![
                FeedStatus {
                    tape: Some("sip".into()),
                    ..FeedStatus::armed(
                        name::ALPACA_EQUITIES,
                        kind::EQUITY_TRADES,
                        vec!["AAPL.US".into()],
                    )
                },
                FeedStatus::armed(name::ALPACA_CRYPTO_TRADES, kind::CRYPTO_TRADES, ids.clone()),
                FeedStatus::armed(name::COINBASE, kind::CRYPTO_QUOTES, ids.clone()),
                FeedStatus::armed(name::KRAKEN, kind::CRYPTO_QUOTES, ids),
            ],
        }
    }

    #[test]
    fn labels_name_the_role() {
        assert_eq!(
            feed_label("trades", Some("ALPACA_IEX")).0,
            "Equity trades · Alpaca IEX"
        );
        assert!(feed_label("trades", Some("ALPACA_CRYPTO"))
            .1
            .contains("bots trade"));
        assert_eq!(
            feed_label("quotes", Some("KRAKEN")).0,
            "Crypto quotes · Kraken"
        );
        assert_eq!(
            feed_label("crypto_mid", None).0,
            "Crypto global mid · consolidator"
        );
        assert_eq!(feed_label("trades", Some("REPLAY")).0, "trades · REPLAY");
    }

    #[test]
    fn tones_are_calendar_aware_on_the_servers_clock() {
        let old = 10 * 60 * NS;
        assert_eq!(
            feed_tone("trades", Some("ALPACA_SIP"), old, CLOSED).0,
            Tone::Neutral
        );
        let (t, s) = feed_tone("trades", Some("ALPACA_SIP"), old, REGULAR);
        assert_eq!(t, Tone::Warn);
        assert!(s.contains("unless the market is on holiday"), "{s}");
        assert_eq!(
            feed_tone("trades", Some("ALPACA_CRYPTO"), old, CLOSED).0,
            Tone::Warn
        );
        assert_eq!(
            feed_tone("quotes", Some("COINBASE"), 90 * NS, CLOSED).0,
            Tone::Warn
        );
        assert_eq!(
            feed_tone("crypto_mid", None, 10 * NS, CLOSED).0,
            Tone::Neutral
        );
    }

    #[test]
    fn the_devbox_shows_crypto_off_neutrally_and_expects_iex() {
        let g = feed_groups(&view(REGULAR, vec![]), Some(&devbox()));
        let iex = g
            .iter()
            .find(|g| g.name.contains("IEX"))
            .expect("iex group");
        assert_eq!(iex.lines[0].tone, Tone::Warn, "armed and nothing stored");
        assert!(iex.lines[0].text.contains("none stored in 15m"));
        let offs: Vec<_> = g.iter().filter(|g| g.off.is_some()).collect();
        assert!(offs.iter().any(|g| g
            .off
            .as_deref()
            .unwrap()
            .contains("ALPACA_CRYPTO_ENABLED is off")));
        assert!(offs
            .iter()
            .any(|g| g.off.as_deref().unwrap().contains("CRYPTO_VENUES is off")));
        assert!(
            g.iter()
                .filter(|g| g.name.contains("rypto"))
                .all(|g| g.lines.iter().all(|l| l.tone != Tone::Warn)),
            "no crypto warnings when crypto is off"
        );
    }

    #[test]
    fn an_armed_local_with_nothing_stored_warns_including_the_mid() {
        let g = feed_groups(&view(REGULAR, vec![]), Some(&local()));
        for want in [
            "Alpaca SIP",
            "Crypto trades",
            "Coinbase",
            "Kraken",
            "global mid",
        ] {
            let grp = g
                .iter()
                .find(|g| g.name.contains(want))
                .unwrap_or_else(|| panic!("{want}"));
            assert!(grp.lines.iter().all(|l| l.tone == Tone::Warn), "{want}");
        }
    }

    #[test]
    fn an_unknown_arming_report_synthesizes_nothing() {
        let stored = view(
            REGULAR,
            vec![row(
                "quotes",
                Some("COINBASE"),
                "BTC-USD.X",
                Some(REGULAR - 5 * NS),
            )],
        );
        let g = feed_groups(&stored, None);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].lines.len(), 1);
        assert_eq!(g[0].lines[0].tone, Tone::Neutral);
        assert!(feed_groups(&view(REGULAR, vec![]), None).is_empty());
    }

    #[test]
    fn an_unexpected_source_is_neutral_under_its_raw_label() {
        let stored = view(
            REGULAR,
            vec![row(
                "trades",
                Some("ALPACA_SIP"),
                "AAPL.US",
                Some(REGULAR - 3600 * NS),
            )],
        );
        let g = feed_groups(&stored, Some(&devbox()));
        let sip = g.iter().find(|g| g.name.contains("Alpaca SIP")).unwrap();
        assert_eq!(sip.lines[0].tone, Tone::Neutral);
        // F-25: a retired tape is not called stalled.
        assert_eq!(
            sip.lines[0].text,
            "last 1h 00m ago · not armed in this deployment"
        );
    }

    #[test]
    fn the_three_states_have_distinct_copy() {
        let empty = copy_empty(900, 345_600);
        assert_eq!(
            empty,
            "Nothing stored in the last 15m, and no live-built 1m bar in 4 days."
        );
        assert_ne!(COPY_ERROR, empty);
        assert_ne!(empty, COPY_ARMING_UNKNOWN);
        assert_ne!(COPY_ERROR, COPY_ARMING_UNKNOWN);
        // The copy states the read's own reach, not a fixed one.
        assert_eq!(
            copy_empty(300, 86_400),
            "Nothing stored in the last 5m, and no live-built 1m bar in 1 day."
        );
        assert!(copy_empty(5_400, 7_200).contains("last 90m"));
        assert!(copy_empty(5_400, 7_200).contains("in 2h"));
    }

    /// IEX has no prints 04:00-08:00 or after 17:00 ET (market.proto), so a
    /// last IEX trade from yesterday is not a stall at 05:00, while a SIP
    /// one is.
    #[test]
    fn iex_is_closed_outside_its_own_hours() {
        // REGULAR minus 6h41m is 05:00 ET on the same weekday.
        let five_am = REGULAR - (6 * 3_600 + 41 * 60) * NS;
        let (t, text) = feed_tone("trades", Some("ALPACA_IEX"), 12 * 3_600 * NS, five_am);
        assert_eq!(t, Tone::Neutral, "{text}");
        assert!(text.contains("IEX closed"), "{text}");
        let (t, _) = feed_tone("trades", Some("ALPACA_SIP"), 12 * 3_600 * NS, five_am);
        assert_eq!(t, Tone::Warn);
    }

    #[test]
    fn binance_is_never_described_as_bid_or_ask() {
        let (_, role) = feed_label("quotes", Some("BINANCE"));
        assert!(role.contains("never the bid or ask"), "{role}");
        assert!(feed_label("quotes", Some("COINBASE"))
            .1
            .starts_with("Bid/ask"));
    }

    #[test]
    fn a_disarmed_equity_feed_names_no_tape() {
        let mut r = devbox();
        let eq = r
            .feeds
            .iter_mut()
            .find(|f| f.name == name::ALPACA_EQUITIES)
            .unwrap();
        *eq = contracts::feeds::FeedStatus::disarmed(
            name::ALPACA_EQUITIES,
            kind::EQUITY_TRADES,
            contracts::feeds::reason::CREDENTIALS_ABSENT,
            Some(contracts::feeds::flag::ALPACA_KEY_ID),
        );
        let g = feed_groups(&view(REGULAR, vec![]), Some(&r));
        let off = g
            .iter()
            .find(|g| g.off.is_some() && g.name.starts_with("Equity"))
            .unwrap();
        assert_eq!(off.name, "Equity trades · Alpaca");
        assert!(off
            .off
            .as_deref()
            .unwrap()
            .contains("ALPACA_KEY_ID is not set"));
    }

    #[test]
    fn the_table_renders() {
        let g = feed_groups(&view(REGULAR, vec![]), Some(&devbox()));
        let html = crate::testing::render(FeedTable, FeedTableProps { groups: g });
        assert!(html.contains("Equity trades · Alpaca IEX"), "{html}");
        assert!(html.contains("Off in this deployment"), "{html}");
    }

    #[test]
    fn the_view_decodes_with_absent_optionals() {
        let v: FeedStatusView = serde_json::from_str(
            r#"{"as_of_ns":1,"window_secs":900,"bar_lookback_secs":345600,"rows":[
                {"stream":"crypto_mid","instrument_id":"BTC-USD.X","count_in_window":2}]}"#,
        )
        .unwrap();
        assert_eq!(v.rows[0].source, None);
        assert_eq!(v.rows[0].last_bar_open_ns, None);
    }
}
