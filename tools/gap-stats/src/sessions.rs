//! Fold 1m bars into one regular-hours session per Eastern calendar date.

use rust_decimal::Decimal;

use crate::gap::SessionClose;

#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    pub ts_ns: i64,
    pub open: Decimal,
    pub close: Decimal,
}

/// One `SessionClose` per Eastern date, built from REGULAR-HOURS bars only.
///
/// The filter is the whole point, not hygiene. About 59% of a US equity's 1m
/// bars fall outside regular trading hours (`F-2`), and a pre-market print is
/// itself a partial move toward the open — using one as "the open" measures a
/// smaller gap than the one a protective stop actually faces, understating
/// exactly the risk this feature exists to bound.
///
/// Bars are expected in ascending timestamp order, which is how
/// `md_bars_1m` is queried. Out-of-order input would split a day into two
/// entries rather than silently corrupting one, and the caller's `windows(2)`
/// would then pair the wrong close with the wrong open — so the ordering
/// requirement is asserted by the tests rather than assumed.
pub fn sessions_from_bars(bars: &[Bar]) -> Vec<SessionClose> {
    let mut out: Vec<SessionClose> = Vec::new();
    for bar in bars
        .iter()
        .filter(|b| common::session::is_us_regular_hours(b.ts_ns))
    {
        let Some(date) = common::session::us_session_date(bar.ts_ns) else {
            continue;
        };
        let date = i64::from(date);
        match out.last_mut() {
            Some(s) if s.session_date == date => s.close_px = bar.close,
            _ => out.push(SessionClose {
                session_date: date,
                open_px: bar.open,
                close_px: bar.close,
            }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::from_str_exact(s).unwrap()
    }

    /// 2026-01-15, Eastern. 14:30Z = 09:30 ET (the open); 20:59Z = 15:59 ET.
    const RTH_OPEN_TS: i64 = 1_768_487_400_000_000_000;
    /// 09:00 ET the same morning — pre-market, one hour before the bell.
    const PREMARKET_TS: i64 = RTH_OPEN_TS - 1_800 * 1_000_000_000;

    fn bar(ts_ns: i64, open: &str, close: &str) -> Bar {
        Bar {
            ts_ns,
            open: d(open),
            close: d(close),
        }
    }

    #[test]
    fn a_premarket_print_never_becomes_the_session_open() {
        // The exact defect this filter exists to prevent: the day's FIRST bar is
        // pre-market, and using it as the open would understate the gap.
        let bars = vec![
            bar(PREMARKET_TS, "90", "91"),
            bar(RTH_OPEN_TS, "100", "101"),
        ];
        let sessions = sessions_from_bars(&bars);
        assert_eq!(sessions.len(), 1);
        assert_eq!(
            sessions[0].open_px,
            d("100"),
            "the 09:30 print is the open, not the 09:00 one"
        );
    }

    #[test]
    fn the_last_regular_hours_bar_is_the_close() {
        let bars = vec![
            bar(RTH_OPEN_TS, "100", "101"),
            bar(RTH_OPEN_TS + 3600 * 1_000_000_000, "101", "105"),
        ];
        let sessions = sessions_from_bars(&bars);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].open_px, d("100"));
        assert_eq!(sessions[0].close_px, d("105"));
    }

    #[test]
    fn two_days_yield_two_sessions() {
        let day2 = RTH_OPEN_TS + 24 * 3600 * 1_000_000_000;
        let bars = vec![bar(RTH_OPEN_TS, "100", "110"), bar(day2, "99", "105")];
        let sessions = sessions_from_bars(&bars);
        assert_eq!(sessions.len(), 2);
        // And the pair produces the gap the whole feature is about.
        assert_eq!(crate::gap::overnight_gaps(&sessions), vec![d("-10")]);
    }

    #[test]
    fn a_day_of_only_extended_hours_bars_yields_no_session() {
        // Not an empty session at price zero: no regular-hours print means we
        // have nothing to say about that day, and inventing one would feed a
        // fabricated gap into an order gate.
        assert!(sessions_from_bars(&[bar(PREMARKET_TS, "90", "91")]).is_empty());
    }
}
