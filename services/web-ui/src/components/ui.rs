//! The design system's shared pieces (UI review, 2026-10): one class string
//! per button intent, one chip shape with a tone, and the refresh tick every
//! polling surface uses.
//!
//! The colours behind these classes are the semantic tokens in `input.css`
//! (`bg-brand`, `bg-buy`, `text-up`, ...), so dark mode is a variable swap and
//! never a second set of classes.

use dioxus::prelude::*;

/// The one primary action on a surface (Sign in, Review order, Analyze,
/// Activate). Replaces the four different "primary" colours the screens grew
/// independently (amber-100, slate-800, emerald, red).
pub const BTN_PRIMARY: &str = "inline-flex min-h-10 items-center justify-center rounded-lg bg-brand px-4 text-sm font-semibold text-on-brand hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-50";

/// A neutral second action next to a primary one (Back to edit, Cancel).
pub const BTN_SECONDARY: &str = "inline-flex min-h-10 items-center justify-center rounded-lg border border-slate-300 bg-white px-4 text-sm font-medium text-slate-800 hover:bg-slate-100 disabled:cursor-not-allowed disabled:opacity-50";

/// Smaller secondary, for table rows.
pub const BTN_ROW: &str = "inline-flex min-h-8 items-center justify-center rounded-md border border-slate-300 bg-white px-3 text-xs font-medium text-slate-800 hover:bg-slate-100 disabled:cursor-not-allowed disabled:opacity-50";

/// Destructive, outlined until the final confirm (Close, Disconnect).
pub const BTN_DANGER_OUTLINE: &str = "inline-flex min-h-8 items-center justify-center rounded-md border border-red-700 bg-transparent px-3 text-xs font-semibold text-red-700 hover:bg-red-50 disabled:cursor-not-allowed disabled:opacity-50";

/// The filled destructive confirm (Confirm close, Close everything now).
pub const BTN_DANGER: &str = "inline-flex min-h-10 items-center justify-center rounded-lg bg-live px-4 text-sm font-bold text-on-fill hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-50";

/// The submit that sends money, coloured by side. A sell must never wear the
/// same green as a buy.
pub fn btn_side(side: &str) -> &'static str {
    if side.eq_ignore_ascii_case("sell") {
        "inline-flex min-h-11 items-center justify-center rounded-lg bg-sell px-4 text-sm font-semibold text-on-fill hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-50"
    } else {
        "inline-flex min-h-11 items-center justify-center rounded-lg bg-buy px-4 text-sm font-semibold text-on-fill hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-50"
    }
}

/// Uppercase mono micro-label above a figure or section.
pub const MICRO_LABEL: &str = "font-mono text-[10.5px] uppercase tracking-[0.13em] text-slate-500";

/// Card surface.
pub const CARD: &str = "rounded-xl border border-slate-200 bg-white";

/// What a chip is saying. Every chip also carries a word, so tone is never
/// the only signal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    Neutral,
    Info,
    Good,
    Warn,
    Bad,
    /// Filled red: halted, unprotected, LIVE.
    Alarm,
    Up,
    Down,
}

/// The chip classes for a tone.
pub fn chip_class(tone: Tone) -> &'static str {
    match tone {
        Tone::Neutral => "inline-flex h-[22px] items-center whitespace-nowrap rounded-[5px] border border-slate-300 bg-slate-100 px-2 font-mono text-[10.5px] font-semibold uppercase tracking-wide text-slate-700",
        Tone::Info => "inline-flex h-[22px] items-center whitespace-nowrap rounded-[5px] border border-brand/30 bg-brand-dim px-2 font-mono text-[10.5px] font-semibold uppercase tracking-wide text-brand-strong",
        Tone::Good => "inline-flex h-[22px] items-center whitespace-nowrap rounded-[5px] border border-emerald-300 bg-emerald-50 px-2 font-mono text-[10.5px] font-semibold uppercase tracking-wide text-emerald-800",
        Tone::Warn => "inline-flex h-[22px] items-center whitespace-nowrap rounded-[5px] border border-amber-300 bg-amber-50 px-2 font-mono text-[10.5px] font-semibold uppercase tracking-wide text-amber-900",
        Tone::Bad => "inline-flex h-[22px] items-center whitespace-nowrap rounded-[5px] border border-red-300 bg-red-50 px-2 font-mono text-[10.5px] font-semibold uppercase tracking-wide text-red-800",
        Tone::Alarm => "inline-flex h-[22px] items-center whitespace-nowrap rounded-[5px] bg-live px-2 font-mono text-[10.5px] font-bold uppercase tracking-wide text-on-fill",
        Tone::Up => "inline-flex h-[22px] items-center whitespace-nowrap rounded-[5px] border border-up/30 bg-up-dim px-2 font-mono text-[10.5px] font-semibold uppercase tracking-wide text-up",
        Tone::Down => "inline-flex h-[22px] items-center whitespace-nowrap rounded-[5px] border border-down/30 bg-down-dim px-2 font-mono text-[10.5px] font-semibold uppercase tracking-wide text-down",
    }
}

/// The badge on a /watch section that nothing scores, alerts, sweeps,
/// briefs or grades from (DECISIONS 45): one word on the header, the
/// reason on hover, in place of a sentence repeated in each section
/// (operator review 2026-12-16).
#[component]
pub fn DisplayOnly(why: String) -> Element {
    rsx! {
        span { class: chip_class(Tone::Neutral), title: "{why}", "Display only" }
    }
}

/// A labelled status chip.
#[component]
pub fn Chip(tone: Tone, label: String, title: Option<String>) -> Element {
    rsx! {
        span { class: chip_class(tone), title, "{label}" }
    }
}

/// The tone for an order side chip (`buy` / `sell`, any case).
pub fn side_tone(side: &str) -> Tone {
    if side.eq_ignore_ascii_case("sell") {
        Tone::Down
    } else {
        Tone::Up
    }
}

/// The tone for an OMS order status string.
pub fn order_status_tone(status: &str) -> Tone {
    match status.to_ascii_lowercase().as_str() {
        "filled" => Tone::Good,
        "partially_filled" => Tone::Warn,
        "rejected" => Tone::Bad,
        "canceled" | "cancelled" | "expired" | "replaced" | "done_for_day" => Tone::Neutral,
        _ => Tone::Info,
    }
}

/// `partially_filled` -> `Partially filled`. Wire values stay on the wire.
pub fn humanize(wire: &str) -> String {
    let spaced = wire.replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A counter that ticks every `ms` in the browser, for `use_resource`s that
/// should refetch. Read it *inside* the resource's async block so the
/// reactive context tracks it.
///
/// Web-only: SSR renders one frame and stops, so a server-side interval would
/// have nothing to refresh.
pub fn use_tick(ms: u32) -> Signal<u32> {
    #[allow(unused_mut)]
    let mut tick = use_signal(|| 0u32);
    #[cfg(feature = "web")]
    use_future(move || async move {
        loop {
            gloo_timers::future::TimeoutFuture::new(ms).await;
            tick.set(tick() + 1);
        }
    });
    #[cfg(not(feature = "web"))]
    let _ = ms;
    tick
}

/// `value`, once it has stayed the same for `ms`: for work that should not
/// run on every keystroke (a paced broker read per prefix of "AAPL").
///
/// Web-only delay: the server renders one frame with the value as it is, so
/// the first browser render matches it.
pub fn use_settled<T: Clone + PartialEq + 'static>(value: Memo<T>, ms: u32) -> Signal<T> {
    #[allow(unused_mut)]
    let mut settled = use_signal(|| value.peek().clone());
    #[cfg(feature = "web")]
    {
        let mut generation = use_signal(|| 0u64);
        use_effect(move || {
            let v = value();
            let n = *generation.peek() + 1;
            generation.set(n);
            spawn(async move {
                gloo_timers::future::TimeoutFuture::new(ms).await;
                if *generation.peek() == n && *settled.peek() != v {
                    settled.set(v);
                }
            });
        });
    }
    #[cfg(not(feature = "web"))]
    let _ = ms;
    settled
}

/// Days since 1970-01-01 -> (year, month 1-12, day 1-31). Howard Hinnant's
/// `civil_from_days`, so this crate needs no date library on WASM.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Day of month of the `n`th Sunday of `month` in `year` (n is 1-based).
fn nth_sunday(year: i64, month: u32, n: u32) -> u32 {
    // Days from epoch to the 1st of the month, via a small search over the
    // inverse (cheap: at most 31 steps from a close estimate).
    let mut days =
        (year - 1970) * 365 + (year - 1969) / 4 - (year - 1901) / 100 + (year - 1601) / 400;
    loop {
        let (y, m, d) = civil_from_days(days);
        if y == year && m == month && d == 1 {
            break;
        }
        days += if (y, m) < (year, month) { 1 } else { -1 };
    }
    // 1970-01-01 was a Thursday: weekday 0 = Sunday -> (days + 4) % 7.
    let weekday = (days + 4).rem_euclid(7) as u32;
    let first_sunday = 1 + (7 - weekday) % 7;
    first_sunday + 7 * (n - 1)
}

/// US Eastern offset in hours for a UTC instant: -4 during DST (second
/// Sunday of March 02:00 local to first Sunday of November 02:00 local),
/// else -5.
fn eastern_offset_hours(utc_secs: i64) -> i64 {
    let (y, _, _) = civil_from_days(utc_secs.div_euclid(86_400));
    let start_day = nth_sunday(y, 3, 2);
    let end_day = nth_sunday(y, 11, 1);
    // 02:00 EST = 07:00 UTC; 02:00 EDT = 06:00 UTC.
    let to_secs = |m: u32, d: u32, utc_hour: i64| {
        let mut days = utc_secs.div_euclid(86_400);
        loop {
            let (yy, mm, dd) = civil_from_days(days);
            if (yy, mm, dd) == (y, m, d) {
                return days * 86_400 + utc_hour * 3_600;
            }
            days += if (yy, mm, dd) < (y, m, d) { 1 } else { -1 };
        }
    };
    let dst_start = to_secs(3, start_day, 7);
    let dst_end = to_secs(11, end_day, 6);
    if utc_secs >= dst_start && utc_secs < dst_end {
        -4
    } else {
        -5
    }
}

/// `ts_ns` moved onto US Eastern wall time: the instant whose UTC clock
/// reads what New York's clock read at `ts_ns`. Only for a chart axis that
/// labels in UTC and cannot be told a time zone; never for a stored time.
pub fn et_wall_ns(ts_ns: i64) -> i64 {
    let utc = ts_ns.div_euclid(1_000_000_000);
    ts_ns + eastern_offset_hours(utc) * 3_600 * 1_000_000_000
}

/// New York's wall-clock hour and minute at `ts_ns`.
pub fn et_hour_minute(ts_ns: i64) -> (i64, i64) {
    let secs = et_wall_ns(ts_ns).div_euclid(1_000_000_000);
    let day = secs.rem_euclid(86_400);
    (day / 3_600, (day % 3_600) / 60)
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// An event timestamp (ns since epoch) as US Eastern wall time, e.g.
/// `Oct 6 11:41:07 ET`. Eastern because that is the market's clock; `—` for
/// a zero or negative stamp, which means "unknown", not 1970.
pub fn format_et(ts_ns: i64) -> String {
    if ts_ns <= 0 {
        return "—".to_string();
    }
    let utc = ts_ns.div_euclid(1_000_000_000);
    let local = utc + eastern_offset_hours(utc) * 3_600;
    let (_, m, d) = civil_from_days(local.div_euclid(86_400));
    let sod = local.rem_euclid(86_400);
    format!(
        "{} {} {:02}:{:02}:{:02} ET",
        MONTHS[(m - 1) as usize],
        d,
        sod / 3_600,
        (sod % 3_600) / 60,
        sod % 60
    )
}

/// `16:00 ET`: the New York wall-clock time of `ts_ns`, to the minute.
pub fn format_et_hm(ts_ns: i64) -> String {
    let utc = ts_ns.div_euclid(1_000_000_000);
    let local = utc + eastern_offset_hours(utc) * 3_600;
    let sod = local.rem_euclid(86_400);
    format!("{:02}:{:02} ET", sod / 3_600, (sod % 3_600) / 60)
}

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// `09:30 ET` when `ts_ns` falls on `now_ns`'s New York date, `Mon 09:30 ET`
/// within the coming week, else `Oct 13 09:30 ET`.
pub fn format_et_day_hm(ts_ns: i64, now_ns: i64) -> String {
    let local_days = |ns: i64| {
        let utc = ns.div_euclid(1_000_000_000);
        (utc + eastern_offset_hours(utc) * 3_600).div_euclid(86_400)
    };
    let (day, today) = (local_days(ts_ns), local_days(now_ns));
    if day == today {
        format_et_hm(ts_ns)
    } else if day > today && day - today < 7 {
        let weekday = (day + 4).rem_euclid(7) as usize;
        format!("{} {}", WEEKDAYS[weekday], format_et_hm(ts_ns))
    } else {
        let (_, m, d) = civil_from_days(day);
        format!("{} {} {}", MONTHS[(m - 1) as usize], d, format_et_hm(ts_ns))
    }
}

/// `YYYY-MM-DD`: the New York date of `ts_ns`.
pub fn et_date(ts_ns: i64) -> String {
    let utc = ts_ns.div_euclid(1_000_000_000);
    let local = utc + eastern_offset_hours(utc) * 3_600;
    let (y, m, d) = civil_from_days(local.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Current time in nanoseconds since the epoch: the browser clock on the
/// `web` build (`std::time::SystemTime::now()` panics on
/// `wasm32-unknown-unknown`), the system clock on the server build.
#[cfg(feature = "web")]
pub fn now_ns() -> i64 {
    (js_sys::Date::now() as i64).saturating_mul(1_000_000)
}

#[cfg(not(feature = "web"))]
pub fn now_ns() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// (weekday with 0 = Sunday, minutes since midnight) in US Eastern time.
/// Knows weekends, not exchange holidays: callers must word what they show
/// so a holiday reads as "probably fine", never as an outage.
pub fn eastern_weekday_minutes(ts_ns: i64) -> (u32, u32) {
    let utc = ts_ns.div_euclid(1_000_000_000);
    let local = utc + eastern_offset_hours(utc) * 3_600;
    let days = local.div_euclid(86_400);
    let weekday = (days + 4).rem_euclid(7) as u32;
    let minutes = (local.rem_euclid(86_400) / 60) as u32;
    (weekday, minutes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hour_minute_and_day_follow_new_york_time() {
        // 2026-03-06 (Fri) 20:30 EST = 2026-03-07 01:30Z; 2026-03-09 (Mon)
        // 04:00 EDT = 08:00Z, across the spring change.
        let fri = 1_772_847_000 * 1_000_000_000;
        let mon = 1_773_043_200 * 1_000_000_000;
        assert_eq!(format_et_hm(fri), "20:30 ET");
        assert_eq!(format_et_hm(mon), "04:00 ET");
        assert_eq!(format_et_day_hm(mon, fri), "Mon 04:00 ET");
        assert_eq!(format_et_day_hm(fri, fri), "20:30 ET");
        assert_eq!(
            format_et_day_hm(mon + 8 * 86_400 * 1_000_000_000, fri),
            "Mar 17 04:00 ET"
        );
        // A past instant is never given a weekday that reads as upcoming.
        assert_eq!(format_et_day_hm(fri, mon), "Mar 6 20:30 ET");
    }

    #[test]
    fn eastern_time_follows_us_daylight_saving() {
        // 2026-10-06 15:41:07 UTC is EDT (UTC-4).
        assert_eq!(format_et(1_791_301_267_000_000_000), "Oct 6 11:41:07 ET");
        // 2026-01-15 15:00:00 UTC is EST (UTC-5).
        assert_eq!(format_et(1_768_489_200_000_000_000), "Jan 15 10:00:00 ET");
        // DST 2026 starts Sun Mar 8 at 07:00 UTC: one second before is EST.
        assert_eq!(format_et(1_772_953_199_000_000_000), "Mar 8 01:59:59 ET");
        assert_eq!(format_et(1_772_953_200_000_000_000), "Mar 8 03:00:00 ET");
        assert_eq!(format_et(0), "—");
        // 2026-10-09 03:30Z is still the 8th in New York.
        assert_eq!(et_date(1_791_516_600_000_000_000), "2026-10-08");
        assert_eq!(et_date(1_791_550_800_000_000_000), "2026-10-09");
    }

    #[test]
    fn eastern_weekday_and_minutes() {
        // Tue 2026-10-06 11:41:07 ET.
        assert_eq!(
            eastern_weekday_minutes(1_791_301_267_000_000_000),
            (2, 11 * 60 + 41)
        );
    }

    #[test]
    fn sell_and_buy_never_share_a_submit_colour() {
        assert_ne!(btn_side("buy"), btn_side("sell"));
        assert!(btn_side("SELL").contains("bg-sell"));
        assert!(btn_side("buy").contains("bg-buy"));
    }

    #[test]
    fn statuses_map_to_distinct_tones() {
        assert_eq!(order_status_tone("filled"), Tone::Good);
        assert_eq!(order_status_tone("rejected"), Tone::Bad);
        assert_eq!(order_status_tone("new"), Tone::Info);
        assert_eq!(order_status_tone("canceled"), Tone::Neutral);
    }

    #[test]
    fn humanize_turns_wire_values_into_words() {
        assert_eq!(humanize("stop_limit"), "Stop limit");
        assert_eq!(humanize("partially_filled"), "Partially filled");
        assert_eq!(humanize(""), "");
    }
}
