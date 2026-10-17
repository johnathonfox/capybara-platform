//! **Vendor feeds** (gap #56): what feed-handlers armed at boot on this
//! deployment, from its own report (`GET /feeds`, `contracts::feeds`).
//!
//! Deployment facts, not account facts. "Armed" means configured and the
//! task is alive, not that the vendor accepted the socket (an Alpaca 406
//! still reads ARMED). A failed read is "unknown", never "nothing armed".
//! The same report explains the quotes table: a crypto row with no armed
//! venue is configuration, not a quiet market.

use contracts::feeds::{
    flag, kind, name, reason, tape, FeedStatus, FeedsReport, MID_QUORUM, NON_USD_TOUCH_VENUES,
};
use dioxus::prelude::*;

use crate::components::ui::{chip_class, Tone, MICRO_LABEL};

pub fn feed_label(name: &str) -> String {
    match name {
        name::ALPACA_EQUITIES => "Alpaca equity trades".into(),
        name::ALPACA_TRADE_UPDATES => "Alpaca order updates (broker stream)".into(),
        name::ALPACA_CRYPTO_TRADES => "Alpaca crypto trades".into(),
        name::CRYPTO_VENUES => "Crypto quote venues".into(),
        name::COINBASE => "Coinbase quotes".into(),
        name::KRAKEN => "Kraken quotes".into(),
        name::BINANCE => "Binance quotes (not a USD touch)".into(),
        name::UNKNOWN_VENUE => "Unrecognised crypto venue".into(),
        other => other.to_string(),
    }
}

/// Why it is not armed, naming the setting.
pub fn reason_line(f: &FeedStatus) -> String {
    let fl = f.flag.as_deref().unwrap_or("its setting");
    match f.disarmed_reason.as_deref() {
        Some(reason::FLAG_OFF) => format!("{fl} is off"),
        Some(reason::CREDENTIALS_ABSENT) => format!("{fl} is not set"),
        Some(reason::CONFIG_INVALID) => format!("{fl} is not a valid setting"),
        Some(reason::UNKNOWN_VENUE) => "an entry in CRYPTO_VENUES is not a known venue".into(),
        Some(reason::NO_INSTRUMENTS) => "no registry instrument trades on this venue".into(),
        Some(reason::BUS_CLIENT_INVALID) => format!("{fl}: the bus client could not be built"),
        Some(reason::DATA_SOURCE) => {
            format!(
                "{fl} is not live here, so no Alpaca market-data socket is opened (BACKLOG F-15)"
            )
        }
        Some(other) => format!("not armed ({other})"),
        None => format!("not armed ({fl})"),
    }
}

/// The feed's state chip. Never ARMED unless armed and running.
pub fn feed_chip(f: &FeedStatus) -> (Tone, String) {
    match (f.armed, f.running) {
        (true, true) => (Tone::Good, "ARMED".into()),
        (true, false) => (
            Tone::Bad,
            format!("STOPPED · {}", f.exit.as_deref().unwrap_or("exited")),
        ),
        (false, _) => (Tone::Neutral, "NOT ARMED".into()),
    }
}

pub fn tape_chip(t: &str) -> (Tone, String) {
    match t {
        tape::IEX => (Tone::Warn, "IEX · partial tape".into()),
        tape::DELAYED_SIP => (Tone::Warn, "SIP · 15-min delayed".into()),
        tape::SIP => (Tone::Neutral, "SIP".into()),
        other => (Tone::Warn, other.to_uppercase()),
    }
}

/// What feeds one quotes-table row, from the report.
#[derive(Debug, Clone, PartialEq)]
pub enum RowFeed {
    /// No report: render as before.
    Unknown,
    EquityTradesOnly {
        tape: Option<String>,
    },
    CryptoLive,
    /// A USD touch, but fewer distinct venues than a mid needs.
    /// `venue_stopped`: an armed venue that lists it has stopped, so the
    /// shortfall is a fault, not only configuration.
    CryptoNoMid {
        venue_stopped: bool,
    },
    /// Armed and live, but only on venues that never reach the USD touch.
    CryptoNoUsdTouch,
    NotArmed {
        flag: String,
    },
    Stopped,
}

/// Whether `f` carries `id`: a registry instrument it was armed with, or a
/// followed equity (DECISIONS 23) its socket subscribes now.
fn lists(f: &FeedStatus, id: &str) -> bool {
    f.instrument_ids
        .iter()
        .chain(&f.followed_ids)
        .any(|i| i == id)
}

/// What a feed row says it carries: `3 instrument(s)`, plus the followed
/// equities the equities stream holds (`3 instrument(s) + 2 followed`).
pub fn carries(f: &FeedStatus) -> String {
    let mut text = format!("{} instrument(s)", f.instrument_ids.len());
    if !f.followed_ids.is_empty() {
        text.push_str(&format!(" + {} followed", f.followed_ids.len()));
    }
    text
}

pub fn tape_row_feed(id: &str, is_crypto: bool, report: Option<&FeedsReport>) -> RowFeed {
    let Some(r) = report else {
        return RowFeed::Unknown;
    };
    if !is_crypto {
        let Some(f) = r.feeds.iter().find(|f| f.kind == kind::EQUITY_TRADES) else {
            return RowFeed::Unknown;
        };
        return match (f.armed, f.running) {
            (true, true) if lists(f, id) => RowFeed::EquityTradesOnly {
                tape: f.tape.clone(),
            },
            (true, true) => RowFeed::NotArmed {
                flag: "not carried by the equity feed".into(),
            },
            (true, false) => RowFeed::Stopped,
            (false, _) => RowFeed::NotArmed {
                flag: f
                    .flag
                    .clone()
                    .unwrap_or_else(|| flag::ALPACA_DATA_FEED.into()),
            },
        };
    }
    let quotes = || {
        r.feeds
            .iter()
            .filter(|f| f.kind == kind::CRYPTO_QUOTES && lists(f, id))
    };
    let usd = |n: &&&str| !NON_USD_TOUCH_VENUES.contains(*n);
    // Distinct venue names: a repeated CRYPTO_VENUES entry is two tasks, but
    // one venue to the consolidator's mid.
    let live: std::collections::BTreeSet<&str> = quotes()
        .filter(|f| f.armed && f.running)
        .map(|f| f.name.as_str())
        .collect();
    let stopped: std::collections::BTreeSet<&str> = quotes()
        .filter(|f| f.armed && !f.running)
        .map(|f| f.name.as_str())
        .filter(|n| !live.contains(n))
        .collect();
    let touch = live.iter().filter(usd).count();
    if touch == 0 {
        // A configured USD venue that died is a fault, whatever a non-USD
        // venue is still doing.
        if stopped.iter().any(|n| usd(&n)) || (live.is_empty() && !stopped.is_empty()) {
            return RowFeed::Stopped;
        }
        if !live.is_empty() {
            return RowFeed::CryptoNoUsdTouch;
        }
        return RowFeed::NotArmed {
            flag: flag::CRYPTO_VENUES.into(),
        };
    }
    if live.len() < MID_QUORUM {
        RowFeed::CryptoNoMid {
            venue_stopped: !stopped.is_empty(),
        }
    } else {
        RowFeed::CryptoLive
    }
}

/// Whether the armed equity trade feed reads the IEX tape (08:00–17:00 ET
/// only). Unknown reads as not IEX: the wider SIP hours warn sooner.
pub fn equity_tape_is_iex(report: Option<&FeedsReport>) -> bool {
    report
        .and_then(|r| r.feeds.iter().find(|f| f.kind == kind::EQUITY_TRADES))
        .is_some_and(|f| f.armed && f.tape.as_deref() == Some(tape::IEX))
}

/// The chart's note on why no live 1m bars can arrive.
#[derive(Debug, Clone, PartialEq)]
pub struct BarFeedNote {
    pub tone: Tone,
    pub text: String,
    pub title: &'static str,
}

const BAR_NOTE_CONFIG: &str =
    "From feed-handlers' arming report: this is configuration, not a stall";
const BAR_NOTE_STOPPED: &str = "From feed-handlers' arming report: the trade feed was armed and its task ended. This is a fault, not configuration; no new bars arrive until feed-handlers restarts.";

/// Why the charted instrument has no live 1m bars, when the report says.
/// Bars are folded from trades: equities from `alpaca_equities`, crypto from
/// `alpaca_crypto_trades`. A stopped feed is a fault and reads as one.
pub fn bar_feed_note(
    charted: &str,
    is_crypto: bool,
    report: Option<&FeedsReport>,
) -> Option<BarFeedNote> {
    let want = if is_crypto {
        name::ALPACA_CRYPTO_TRADES
    } else {
        name::ALPACA_EQUITIES
    };
    let f = report?.feeds.iter().find(|f| f.name == want)?;
    let config = |text: String| BarFeedNote {
        tone: Tone::Neutral,
        text,
        title: BAR_NOTE_CONFIG,
    };
    match (f.armed, f.running) {
        (false, _) => Some(config(format!("No live 1m bars: {}", reason_line(f)))),
        (true, false) => Some(BarFeedNote {
            tone: Tone::Bad,
            text: format!(
                "No live 1m bars: the trade feed stopped ({})",
                f.exit.as_deref().unwrap_or("exited")
            ),
            title: BAR_NOTE_STOPPED,
        }),
        (true, true) if !lists(f, charted) => Some(config(
            "No live 1m bars: the trade feed does not carry this instrument".into(),
        )),
        _ => None,
    }
}

pub const FEEDS_FOOTNOTE: &str =
    "Armed means configured and the task is alive, not that the vendor accepted the connection.";

#[component]
pub fn FeedsCard(report: Option<Result<FeedsReport, ()>>) -> Element {
    rsx! {
        section { class: "mt-6 rounded-xl border border-slate-200 bg-white p-4",
            div { class: "mb-2 flex items-baseline gap-3",
                h2 { class: "text-base font-semibold text-slate-900", "Vendor feeds" }
                span { class: MICRO_LABEL, "Vendor feeds · this deployment" }
            }
            match report {
                None => rsx! { p { class: "text-sm text-slate-500", "Reading feed status…" } },
                Some(Err(())) => rsx! {
                    p { class: "text-sm text-amber-800", role: "status",
                        "Feed status unknown: feed-handlers could not be read. This is not the same as nothing armed."
                    }
                },
                Some(Ok(r)) if r.feeds.is_empty() => rsx! {
                    p { class: "text-sm text-amber-800", role: "status",
                        "feed-handlers reported no feeds at all."
                    }
                },
                Some(Ok(r)) => rsx! {
                    ul { class: "divide-y divide-slate-100 text-sm",
                        for (i , f) in r.feeds.iter().enumerate() {
                            {
                                let (tone, chip) = feed_chip(f);
                                let tape = f.tape.as_deref().map(tape_chip);
                                let why = (!f.armed).then(|| reason_line(f));
                                rsx! {
                                    li { key: "{i}", class: "flex flex-wrap items-baseline gap-x-3 gap-y-1 py-1.5",
                                        span { class: "min-w-[14rem] text-slate-800", "{feed_label(&f.name)}" }
                                        span { class: chip_class(tone), "{chip}" }
                                        if let Some((t, label)) = tape {
                                            span { class: chip_class(t), "{label}" }
                                        }
                                        if let Some(w) = why {
                                            span { class: "text-xs text-slate-500", "{w}" }
                                        }
                                        if f.armed && !f.instrument_ids.is_empty() {
                                            span {
                                                class: "text-xs text-slate-500",
                                                title: "{f.followed_ids.join(\", \")}",
                                                "{carries(f)}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    p { class: "mt-2 text-xs text-slate-500", "{FEEDS_FOOTNOTE}" }
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed(name: &str, kind: &str, ids: &[&str]) -> FeedStatus {
        FeedStatus::armed(name, kind, ids.iter().map(|s| s.to_string()).collect())
    }

    fn report(feeds: Vec<FeedStatus>) -> FeedsReport {
        FeedsReport {
            generated_at_ns: 2,
            started_at_ns: 1,
            feeds,
        }
    }

    /// The devbox today: IEX equities, broker stream on, no crypto feeds.
    fn devbox() -> FeedsReport {
        report(vec![
            FeedStatus {
                tape: Some("iex".into()),
                ..armed(name::ALPACA_EQUITIES, kind::EQUITY_TRADES, &["AAPL.US"])
            },
            armed(name::ALPACA_TRADE_UPDATES, kind::BROKER_ORDER_UPDATES, &[]),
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
        ])
    }

    #[test]
    fn chips_never_say_armed_unless_armed_and_running() {
        assert_eq!(feed_chip(&devbox().feeds[0]), (Tone::Good, "ARMED".into()));
        let stopped = FeedStatus {
            running: false,
            exit: Some("panicked".into()),
            ..devbox().feeds[0].clone()
        };
        assert_eq!(
            feed_chip(&stopped),
            (Tone::Bad, "STOPPED · panicked".into())
        );
        assert_eq!(feed_chip(&devbox().feeds[2]).1, "NOT ARMED");
        assert_eq!(reason_line(&devbox().feeds[2]), "CRYPTO_VENUES is off");
        // A newer feed-handlers' unknown reason: still not armed, no panic.
        let odd = FeedStatus {
            disarmed_reason: Some("quota".into()),
            ..devbox().feeds[2].clone()
        };
        assert_eq!(feed_chip(&odd).1, "NOT ARMED");
        assert_eq!(reason_line(&odd), "not armed (quota)");
        // F-15: a replay environment says why its sockets are not open.
        let replay = FeedStatus {
            disarmed_reason: Some(reason::DATA_SOURCE.into()),
            flag: Some(flag::DATA_SOURCE.into()),
            ..devbox().feeds[2].clone()
        };
        assert_eq!(
            reason_line(&replay),
            "DATA_SOURCE is not live here, so no Alpaca market-data socket is opened (BACKLOG F-15)"
        );
        assert_eq!(tape_chip("iex"), (Tone::Warn, "IEX · partial tape".into()));
        assert_eq!(tape_chip("delayed_sip").1, "SIP · 15-min delayed");
        assert_eq!(tape_chip("sip").0, Tone::Neutral);
    }

    #[test]
    fn crypto_rows_name_why_they_are_empty() {
        let id = "BTC-USD.X";
        assert_eq!(tape_row_feed(id, true, None), RowFeed::Unknown);
        assert_eq!(
            tape_row_feed(id, true, Some(&devbox())),
            RowFeed::NotArmed {
                flag: "CRYPTO_VENUES".into()
            }
        );
        let venue = |n: &str| armed(n, kind::CRYPTO_QUOTES, &[id]);
        let with = |fs: Vec<FeedStatus>| report(fs);
        assert_eq!(
            tape_row_feed(id, true, Some(&with(vec![venue("binance")]))),
            RowFeed::CryptoNoUsdTouch,
            "binance alone is no USD touch, but it is armed"
        );
        assert_eq!(
            tape_row_feed(id, true, Some(&with(vec![venue("coinbase")]))),
            RowFeed::CryptoNoMid {
                venue_stopped: false
            }
        );
        // A repeated CRYPTO_VENUES entry is one venue to the mid.
        assert_eq!(
            tape_row_feed(
                id,
                true,
                Some(&with(vec![venue("coinbase"), venue("coinbase")]))
            ),
            RowFeed::CryptoNoMid {
                venue_stopped: false
            }
        );
        assert_eq!(
            tape_row_feed(
                id,
                true,
                Some(&with(vec![venue("coinbase"), venue("kraken")]))
            ),
            RowFeed::CryptoLive
        );
        assert!(matches!(
            tape_row_feed(
                id,
                true,
                Some(&with(vec![armed(
                    "coinbase",
                    kind::CRYPTO_QUOTES,
                    &["ETH-USD.X"]
                )]))
            ),
            RowFeed::NotArmed { .. }
        ));
        let dead = FeedStatus {
            running: false,
            exit: Some("failed".into()),
            ..venue("coinbase")
        };
        assert_eq!(
            tape_row_feed(id, true, Some(&with(vec![dead.clone()]))),
            RowFeed::Stopped
        );
        // The only USD venue died while Binance lives: still a fault.
        assert_eq!(
            tape_row_feed(id, true, Some(&with(vec![dead.clone(), venue("binance")]))),
            RowFeed::Stopped
        );
        // One venue left of two: no mid, and the cause is the stopped one.
        assert_eq!(
            tape_row_feed(id, true, Some(&with(vec![dead, venue("kraken")]))),
            RowFeed::CryptoNoMid {
                venue_stopped: true
            }
        );
    }

    #[test]
    fn equity_rows_carry_the_tape() {
        assert_eq!(
            tape_row_feed("AAPL.US", false, Some(&devbox())),
            RowFeed::EquityTradesOnly {
                tape: Some("iex".into())
            }
        );
    }

    /// DECISIONS 23: a followed equity the stream subscribes is carried by
    /// the equity feed, and the row counts it apart from the registry's.
    #[test]
    fn a_followed_equity_on_the_stream_is_carried_and_counted() {
        let mut feeds = devbox();
        feeds.feeds[0].followed_ids = vec!["NVDA.US".into(), "TSLA.US".into()];
        assert_eq!(
            tape_row_feed("NVDA.US", false, Some(&feeds)),
            RowFeed::EquityTradesOnly {
                tape: Some("iex".into())
            }
        );
        assert_eq!(carries(&feeds.feeds[0]), "1 instrument(s) + 2 followed");
        assert_eq!(
            tape_row_feed("NVDA.US", false, Some(&devbox())),
            RowFeed::NotArmed {
                flag: "not carried by the equity feed".into()
            },
            "not followed, not carried"
        );
        assert_eq!(carries(&devbox().feeds[0]), "1 instrument(s)");
    }

    #[test]
    fn the_bar_note_names_the_trade_feed_setting() {
        let note = bar_feed_note("BTC-USD.X", true, Some(&devbox())).unwrap();
        assert_eq!(note.text, "No live 1m bars: ALPACA_CRYPTO_ENABLED is off");
        assert_eq!(note.tone, Tone::Neutral);
        assert_eq!(bar_feed_note("AAPL.US", false, Some(&devbox())), None);
        assert_eq!(bar_feed_note("BTC-USD.X", true, None), None);
        // The setting's own reason, never "is off" for a missing or bad value.
        let mut r = devbox();
        r.feeds[0] = FeedStatus::disarmed(
            name::ALPACA_EQUITIES,
            kind::EQUITY_TRADES,
            reason::CONFIG_INVALID,
            Some(flag::ALPACA_DATA_FEED),
        );
        assert_eq!(
            bar_feed_note("AAPL.US", false, Some(&r)).unwrap().text,
            "No live 1m bars: ALPACA_DATA_FEED is not a valid setting"
        );
        // A feed that stopped is a fault: never grey, never "configuration".
        let mut r = devbox();
        r.feeds[0].running = false;
        r.feeds[0].exit = Some("failed".into());
        let note = bar_feed_note("AAPL.US", false, Some(&r)).unwrap();
        assert_eq!(note.tone, Tone::Bad);
        assert!(note.text.contains("stopped (failed)"), "{note:?}");
        assert!(!note.title.contains("configuration, not"), "{note:?}");
    }

    #[test]
    fn a_failed_read_is_unknown_never_nothing_armed() {
        let html = crate::testing::render(
            FeedsCard,
            FeedsCardProps {
                report: Some(Err(())),
            },
        );
        assert!(html.contains("Feed status unknown"), "{html}");
        let html = crate::testing::render(
            FeedsCard,
            FeedsCardProps {
                report: Some(Ok(devbox())),
            },
        );
        assert!(html.contains("this deployment"), "{html}");
        assert!(html.contains("CRYPTO_VENUES is off"), "{html}");
        assert!(html.contains("IEX · partial tape"), "{html}");
    }
}
