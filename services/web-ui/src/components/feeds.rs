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
    /// A USD touch, but fewer venues than a mid needs.
    CryptoNoMid,
    NotArmed {
        flag: String,
    },
    Stopped,
}

fn lists(f: &FeedStatus, id: &str) -> bool {
    f.instrument_ids.iter().any(|i| i == id)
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
    let quotes = || r.feeds.iter().filter(|f| f.kind == kind::CRYPTO_QUOTES);
    let live: Vec<&FeedStatus> = quotes()
        .filter(|f| f.armed && f.running && lists(f, id))
        .collect();
    let touch = live
        .iter()
        .filter(|f| !NON_USD_TOUCH_VENUES.contains(&f.name.as_str()))
        .count();
    let stopped = quotes().any(|f| f.armed && !f.running && lists(f, id));
    if touch == 0 {
        return if stopped && live.is_empty() {
            RowFeed::Stopped
        } else {
            RowFeed::NotArmed {
                flag: flag::CRYPTO_VENUES.into(),
            }
        };
    }
    if live.len() < MID_QUORUM {
        RowFeed::CryptoNoMid
    } else {
        RowFeed::CryptoLive
    }
}

/// Why the charted instrument has no live 1m bars, when the report says.
/// Bars are folded from trades: equities from `alpaca_equities`, crypto from
/// `alpaca_crypto_trades`.
pub fn bar_feed_note(
    charted: &str,
    is_crypto: bool,
    report: Option<&FeedsReport>,
) -> Option<String> {
    let want = if is_crypto {
        name::ALPACA_CRYPTO_TRADES
    } else {
        name::ALPACA_EQUITIES
    };
    let f = report?.feeds.iter().find(|f| f.name == want)?;
    match (f.armed, f.running) {
        (false, _) => Some(format!(
            "No live 1m bars: {}",
            f.flag
                .as_deref()
                .map(|fl| format!("{fl} is off"))
                .unwrap_or_else(|| reason_line(f))
        )),
        (true, false) => Some(format!(
            "No live 1m bars: the trade feed stopped ({})",
            f.exit.as_deref().unwrap_or("exited")
        )),
        (true, true) if !lists(f, charted) => {
            Some("No live 1m bars: the trade feed does not carry this instrument".into())
        }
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
                                            span { class: "text-xs text-slate-500", "{f.instrument_ids.len()} instrument(s)" }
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
            RowFeed::NotArmed {
                flag: "CRYPTO_VENUES".into()
            },
            "binance alone is no USD touch"
        );
        assert_eq!(
            tape_row_feed(id, true, Some(&with(vec![venue("coinbase")]))),
            RowFeed::CryptoNoMid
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
            tape_row_feed(id, true, Some(&with(vec![dead]))),
            RowFeed::Stopped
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

    #[test]
    fn the_bar_note_names_the_trade_feed_setting() {
        assert_eq!(
            bar_feed_note("BTC-USD.X", true, Some(&devbox())).as_deref(),
            Some("No live 1m bars: ALPACA_CRYPTO_ENABLED is off")
        );
        assert_eq!(bar_feed_note("AAPL.US", false, Some(&devbox())), None);
        assert_eq!(bar_feed_note("BTC-USD.X", true, None), None);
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
