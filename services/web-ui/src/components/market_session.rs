//! The shell's market session chip (gap #23): whether the US equity market is
//! open, as core-api's order path sees it (`GET /market/session`).
//!
//! The broker's own clock knows half days and holidays; the fixed windows do
//! not, so a schedule answer is labelled `(SCHEDULE)` and toned as a warning.
//! A failed read is `SESSION UNKNOWN` and never claims open or closed. A phase
//! whose end has passed is shown as `SESSION …` until the next read, never as
//! the phase that ended: the chip re-renders and re-reads at the reported
//! `phase_until` (judged on the browser's clock).

use dioxus::prelude::*;

use crate::api::MarketSessionView;
use crate::components::ui::{
    chip_class, eastern_weekday_minutes, format_et_day_hm, format_et_hm, now_ns, use_tick, Tone,
};

/// How often the chip re-reads core-api. core-api answers from its cached
/// broker clock, so this costs a broker call only when a phase has ended.
pub const MARKET_SESSION_REFRESH_MS: u32 = 60_000;

const TAIL: &str = "US equity session. Crypto trades around the clock.";

fn reason_words(reason: Option<&str>) -> String {
    match reason {
        Some("no_broker_client") => "core-api has no broker connection".into(),
        Some("broker_unreachable") => "the broker's clock could not be read".into(),
        Some("broker_phase_unmodelled") => {
            "the broker reported a phase this platform does not model".into()
        }
        Some(other) => other.replace('_', " "),
        None => "the broker did not answer".into(),
    }
}

/// `(tone, label, title)` for the chip.
pub fn session_chip(
    res: Option<&Result<MarketSessionView, String>>,
    now_ns: i64,
) -> (Tone, String, String) {
    let v = match res {
        None => {
            return (
                Tone::Neutral,
                "SESSION …".into(),
                format!("Checking the market session. {TAIL}"),
            )
        }
        Some(Err(_)) => {
            return (
                Tone::Warn,
                "SESSION UNKNOWN".into(),
                format!("Could not read the market session from core-api. {TAIL}"),
            )
        }
        Some(Ok(v)) => v,
    };
    if v.phase_until_ns.is_some_and(|u| now_ns >= u) {
        return (
            Tone::Neutral,
            "SESSION …".into(),
            format!("Re-checking: the phase last reported has ended. {TAIL}"),
        );
    }
    let at = |ts: Option<i64>| match ts {
        Some(t) => format_et_day_hm(t, now_ns),
        None => "an unknown time".into(),
    };
    let until = at(v.phase_until_ns);
    let (tone, label, what) = match v.phase.as_str() {
        "regular" => {
            let close = v.phase_until_ns.map(format_et_hm);
            match close.as_deref() {
                Some(c) if c != "16:00 ET" => (
                    Tone::Good,
                    format!("MARKET OPEN · CLOSES {}", c.trim_end_matches(" ET")),
                    format!("Regular session; early close today at {c}."),
                ),
                _ => (
                    Tone::Good,
                    "MARKET OPEN".to_string(),
                    format!("Regular session until {until}."),
                ),
            }
        }
        "pre_market" => (
            Tone::Info,
            "PRE-MARKET".to_string(),
            if v.next_open_ns.is_some() && v.next_open_ns == v.phase_until_ns {
                format!("Pre-market; the regular session opens {until}.")
            } else {
                format!(
                    "Pre-market until {until}; the regular session opens {}.",
                    at(v.next_open_ns)
                )
            },
        ),
        "after_hours" => (
            Tone::Info,
            "AFTER-HOURS".to_string(),
            format!("Extended session until {until}."),
        ),
        "closed" => {
            let weekday = (1..=5).contains(&eastern_weekday_minutes(now_ns).0);
            let label = if v.is_market_day == Some(false) && weekday {
                "CLOSED · HOLIDAY"
            } else {
                "CLOSED"
            };
            (
                Tone::Neutral,
                label.to_string(),
                format!(
                    "Closed. The regular session opens {}; pre-market from {until}.",
                    at(v.next_open_ns)
                ),
            )
        }
        other => {
            return (
                Tone::Warn,
                "SESSION UNKNOWN".into(),
                format!("core-api reported a phase this page does not know ({other}). {TAIL}"),
            )
        }
    };
    if v.source == "broker" {
        (
            tone,
            label,
            format!("{what} From the broker's clock. {TAIL}"),
        )
    } else {
        (
            Tone::Warn,
            format!("{label} (SCHEDULE)"),
            format!(
                "{what} Fixed 04:00/09:30/16:00/20:00 ET windows, because {}: holidays and early closes are not known. {TAIL}",
                reason_words(v.fallback_reason.as_deref())
            ),
        )
    }
}

/// The chip itself, polled every [`MARKET_SESSION_REFRESH_MS`].
#[component]
pub fn MarketSessionChip() -> Element {
    let tick = use_tick(MARKET_SESSION_REFRESH_MS);
    #[allow(unused_mut)]
    let mut res = use_resource(move || async move {
        let _ = tick();
        crate::api::market_session()
            .await
            .map_err(|e| e.to_string())
    });
    // Bumped when the reported phase ends, so the chip stops showing it at
    // the boundary itself rather than on the next 60 s tick, and reads the
    // next phase at once.
    #[allow(unused_mut)]
    let mut ended = use_signal(|| 0u32);
    #[cfg(feature = "web")]
    {
        let until = use_memo(move || res().and_then(|r| r.ok()).and_then(|v| v.phase_until_ns));
        use_effect(move || {
            let Some(u) = until() else { return };
            spawn(async move {
                // Half a second past the boundary, so core-api's cache has
                // expired too. Bounded to what the timer can hold (~49 days).
                let wait_ms = ((u - now_ns()) / 1_000_000 + 500).clamp(0, i64::from(u32::MAX));
                gloo_timers::future::TimeoutFuture::new(wait_ms as u32).await;
                ended += 1;
                res.restart();
            });
        });
    }
    // Read both here, so the staleness check re-runs on each.
    let _ = (tick(), ended());
    let (tone, label, title) = session_chip(res().as_ref(), now_ns());
    rsx! {
        span {
            class: chip_class(tone),
            role: "status",
            title: "{title}",
            "aria-label": "{label}. {title}",
            "{label}"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: i64 = 3_600 * 1_000_000_000;
    /// Thursday 2026-08-13 12:00 EDT.
    const THU_NOON: i64 = 1_786_636_800 * 1_000_000_000;

    fn view(source: &str, phase: &str, until: i64) -> MarketSessionView {
        MarketSessionView {
            source: source.into(),
            phase: phase.into(),
            broker_phase: None,
            phase_until_ns: Some(until),
            next_open_ns: Some(until + 2 * H),
            next_close_ns: None,
            is_market_day: (source == "broker").then_some(true),
            broker_ts_ns: None,
            checked_at_ns: THU_NOON,
            fallback_reason: (source != "broker").then(|| "broker_unreachable".into()),
        }
    }

    fn chip(v: MarketSessionView, now: i64) -> (Tone, String, String) {
        session_chip(Some(&Ok(v)), now)
    }

    #[test]
    fn a_normal_regular_session_is_open_until_four() {
        let (tone, label, title) = chip(view("broker", "regular", THU_NOON + 4 * H), THU_NOON);
        assert_eq!((tone, label.as_str()), (Tone::Good, "MARKET OPEN"));
        assert!(title.contains("until 16:00 ET"), "{title}");
        assert!(title.contains("broker's clock"));
        assert!(title.ends_with("Crypto trades around the clock."));
    }

    #[test]
    fn an_early_close_is_named_on_the_chip() {
        let (_, label, title) = chip(view("broker", "regular", THU_NOON + H), THU_NOON);
        assert_eq!(label, "MARKET OPEN · CLOSES 13:00");
        assert!(title.contains("early close today at 13:00 ET"), "{title}");
    }

    #[test]
    fn pre_market_and_after_hours_say_when_they_end() {
        let (tone, label, title) = chip(view("broker", "pre_market", THU_NOON + H), THU_NOON);
        assert_eq!((tone, label.as_str()), (Tone::Info, "PRE-MARKET"));
        assert!(
            title.contains("Pre-market until 13:00 ET; the regular session opens 15:00 ET"),
            "{title}"
        );
        // The usual morning: pre-market ends at the open, said once.
        let mut v = view("broker", "pre_market", THU_NOON + H);
        v.next_open_ns = v.phase_until_ns;
        assert!(chip(v, THU_NOON)
            .2
            .starts_with("Pre-market; the regular session opens 13:00 ET."));
        // A half day: post ends at 17:00, not 20:00.
        let (_, label, title) = chip(view("broker", "after_hours", THU_NOON + 5 * H), THU_NOON);
        assert_eq!(label, "AFTER-HOURS");
        assert!(title.contains("until 17:00 ET"), "{title}");
    }

    #[test]
    fn a_weekday_with_no_market_day_is_a_holiday() {
        let mut v = view("broker", "closed", THU_NOON + 16 * H);
        v.is_market_day = Some(false);
        let (tone, label, title) = chip(v.clone(), THU_NOON);
        assert_eq!((tone, label.as_str()), (Tone::Neutral, "CLOSED · HOLIDAY"));
        assert!(title.contains("pre-market from Fri 04:00 ET"), "{title}");
        // A Saturday is closed, not a holiday.
        let sat = THU_NOON + 48 * H;
        v.phase_until_ns = Some(sat + 40 * H);
        assert_eq!(chip(v, sat).1, "CLOSED");
    }

    #[test]
    fn a_schedule_answer_is_marked_and_warns() {
        let (tone, label, title) = chip(view("schedule", "regular", THU_NOON + 4 * H), THU_NOON);
        assert_eq!(
            (tone, label.as_str()),
            (Tone::Warn, "MARKET OPEN (SCHEDULE)")
        );
        assert!(
            title.contains("holidays and early closes are not known"),
            "{title}"
        );
        assert!(
            title.contains("the broker's clock could not be read"),
            "{title}"
        );
    }

    #[test]
    fn unknown_failed_loading_and_stale_never_claim_a_phase() {
        let (tone, label, _) = session_chip(Some(&Err("x".into())), THU_NOON);
        assert_eq!((tone, label.as_str()), (Tone::Warn, "SESSION UNKNOWN"));
        assert_eq!(session_chip(None, THU_NOON).1, "SESSION …");
        assert_eq!(
            chip(view("broker", "auction", THU_NOON + H), THU_NOON).1,
            "SESSION UNKNOWN"
        );
        // The phase it reported ended: the old phase is not shown.
        let (_, label, title) = chip(view("broker", "regular", THU_NOON), THU_NOON);
        assert_eq!(label, "SESSION …");
        assert!(title.contains("has ended"));
    }

    #[test]
    fn the_chip_renders_its_label_and_title() {
        let html = crate::testing::render_root(MarketSessionChip);
        assert!(
            html.contains("SESSION …"),
            "SSR renders the loading state: {html}"
        );
        assert!(html.contains("role=\"status\""));
    }
}
