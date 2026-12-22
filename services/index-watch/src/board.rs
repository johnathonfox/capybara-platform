//! Pure arithmetic over vendor facts: each name's reference from its
//! completed daily bars, the New York clock, and the board row. Decimal
//! throughout (principle 4); nothing here reads the network or the clock.

use chrono::{DateTime, NaiveDate, Timelike, Utc};
use chrono_tz::America::New_York;
use context_sources::{DailyBar, Snapshot};
use contracts::watch::{BoardRow, TrendBar};
use indicators::Ohlc;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use crate::detect::{Reference, Tick};

pub const ATR_PERIOD: usize = 14;
/// Completed sessions read per name: Wilder's ATR settles over about four
/// periods, and the board shows 20 closes.
pub const BARS: u32 = 60;
const SPARK: usize = 20;
/// Sessions on the fund's trend chart: about nine months, enough for a
/// 50-session average to cover most of it. Display only (DECISIONS 45).
pub const TREND_BARS: u32 = 180;

/// Bars from sessions before `today`, oldest first: today's partial bar
/// never feeds a reference.
pub fn completed(bars: &[DailyBar], today: NaiveDate) -> Vec<&DailyBar> {
    let mut v: Vec<&DailyBar> = bars.iter().filter(|b| b.session < today).collect();
    v.sort_by_key(|b| b.session);
    v
}

pub fn reference(done: &[&DailyBar]) -> Option<Reference> {
    let last = done.last()?;
    let ohlc: Vec<Ohlc> = done
        .iter()
        .map(|b| Ohlc {
            high: b.high,
            low: b.low,
            close: b.close,
        })
        .collect();
    let atr = indicators::atr(&ohlc, ATR_PERIOD)?;
    let vols: Vec<Decimal> = done.iter().rev().take(20).map(|b| b.volume).collect();
    let avg_volume20 = (vols.len() == 20).then(|| vols.iter().copied().sum::<Decimal>() / dec!(20));
    Some(Reference {
        atr,
        ref_close: last.close,
        avg_volume20,
    })
}

/// The overnight session's start, 20:00 ET: from then on the day's regular
/// session is over and its bar is the board's reference.
pub const OVERNIGHT_START_MIN: u32 = 20 * 60;

/// The trading day the board measures for (operator 2026-12-16): the New
/// York date, or the next one from 20:00 ET, when the overnight session
/// opens the next trading day. The chart, the price panel and the gap
/// alerts already roll there; the board did not, so from 20:00 its "day"
/// ran from the session before the one just closed (SOXL +25.65% "today"
/// beside +5.18% from the 12-16 close). Bars before this day are the
/// completed ones.
pub fn bar_day(today: NaiveDate, minute: u32) -> NaiveDate {
    if minute >= OVERNIGHT_START_MIN {
        today.succ_opt().unwrap_or(today)
    } else {
        today
    }
}

/// New York date and minutes after midnight for a UTC instant.
pub fn ny(t: DateTime<Utc>) -> (NaiveDate, u32) {
    let l = t.with_timezone(&New_York);
    (l.date_naive(), l.hour() * 60 + l.minute())
}

/// The share of 09:30–16:00 passed at `minute`, 0..=1.
pub fn session_elapsed(minute: u32) -> Decimal {
    let open = 9 * 60 + 30;
    let len = Decimal::from(390);
    let m = Decimal::from(minute.saturating_sub(open).min(390));
    (m / len).round_dp(4)
}

/// The tick a snapshot gives, when it has a trade.
pub fn tick(s: &Snapshot, today: NaiveDate) -> Option<Tick> {
    let t = s.last_trade.as_ref()?;
    let (at_date, at_minute) = ny(t.at);
    let day_volume = s
        .daily
        .as_ref()
        .filter(|d| d.session == today)
        .map(|d| d.volume);
    Some(Tick {
        symbol: s.symbol.clone(),
        price: t.price,
        at_ns: t.at.timestamp_nanos_opt().unwrap_or(0),
        at_date,
        at_minute,
        day_volume,
    })
}

fn pct(from: Decimal, to: Decimal) -> Option<Decimal> {
    (!from.is_zero()).then(|| ((to - from) / from * dec!(100)).round_dp(2))
}

/// Whether `a`'s last trade is later than `b`'s (a missing trade is never
/// fresher; anything beats nothing).
pub fn fresher(a: Option<&Snapshot>, b: Option<&Snapshot>) -> bool {
    let at = |s: Option<&Snapshot>| s.and_then(|s| s.last_trade.as_ref()).map(|t| t.at);
    match (at(a), at(b)) {
        (Some(x), Some(y)) => x > y,
        (Some(_), None) => true,
        _ => false,
    }
}

/// One board row from what is known about a name this tick.
pub fn row(
    symbol: &str,
    role: &str,
    snapshot: Option<&Snapshot>,
    done: &[&DailyBar],
    reference: Option<&Reference>,
    move_window_atr: Option<Decimal>,
    rel_volume: Option<Decimal>,
) -> BoardRow {
    let trade = snapshot.and_then(|s| s.last_trade.as_ref());
    let last = trade.map(|t| t.price);
    let prev_close = reference.map(|r| r.ref_close);
    let back = |n: usize| {
        done.len()
            .checked_sub(n)
            .and_then(|i| done.get(i))
            .map(|b| b.close)
    };
    let change = |from: Option<Decimal>| match (from, last) {
        (Some(f), Some(l)) => pct(f, l),
        _ => None,
    };
    BoardRow {
        symbol: symbol.to_string(),
        role: role.into(),
        last,
        last_trade_ns: trade.and_then(|t| t.at.timestamp_nanos_opt()),
        prev_close,
        change_pct: change(prev_close),
        change_5d_pct: change(back(5)),
        change_20d_pct: change(back(20)),
        atr14: reference.map(|r| r.atr.round_dp(4)),
        atr_pct: reference.and_then(|r| pct(r.ref_close, r.ref_close + r.atr)),
        move_window_atr,
        move_5m_atr: None,
        move_15m_atr: None,
        last_source: None,
        rel_volume,
        closes: done
            .iter()
            .rev()
            .take(SPARK)
            .rev()
            .map(|b| b.close)
            .collect(),
    }
}

/// The fund's trend chart: its stored daily bars up to `today`, with the
/// snapshot's session bar laid over them (today's, still trading, or the
/// session the stored bars already end on, which it replaces), oldest
/// first. A bar dated after `today` is dropped.
pub fn trend(bars: &[DailyBar], session: Option<&DailyBar>, today: NaiveDate) -> Vec<TrendBar> {
    let mut by_day: std::collections::BTreeMap<NaiveDate, &DailyBar> = bars
        .iter()
        .filter(|b| b.session <= today)
        .map(|b| (b.session, b))
        .collect();
    if let Some(s) = session.filter(|s| s.session <= today) {
        by_day.insert(s.session, s);
    }
    by_day
        .values()
        .map(|b| TrendBar {
            session: b.session.format("%Y-%m-%d").to_string(),
            open: b.open,
            high: b.high,
            low: b.low,
            close: b.close,
            volume: b.volume,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use context_sources::TradeFacts;

    fn bar(day: u32, close: Decimal) -> DailyBar {
        DailyBar {
            symbol: "X".into(),
            session: NaiveDate::from_ymd_opt(2026, 10, 1).unwrap() + chrono::Days::new(day as u64),
            open: close,
            high: close + dec!(1),
            low: close - dec!(1),
            close,
            volume: dec!(1000),
            vwap: None,
            trades: None,
        }
    }

    #[test]
    fn todays_partial_bar_never_feeds_the_reference() {
        let bars: Vec<DailyBar> = (0..30).map(|d| bar(d, Decimal::from(100 + d))).collect();
        let today = bars[29].session;
        let done = completed(&bars, today);
        assert_eq!(done.len(), 29);
        let r = reference(&done).unwrap();
        assert_eq!(r.ref_close, dec!(128));
        // Every true range is 2 (high-low 2, one-point steps inside it).
        assert_eq!(r.atr, dec!(2));
        assert_eq!(r.avg_volume20, Some(dec!(1000)));
    }

    #[test]
    fn the_fresher_trade_wins_and_nothing_never_does() {
        let snap = |secs: i64| Snapshot {
            symbol: "QQQ".into(),
            last_trade: Some(TradeFacts {
                price: dec!(500),
                size: dec!(1),
                at: Utc.timestamp_opt(secs, 0).unwrap(),
            }),
            quote: None,
            daily: None,
            prev_daily: None,
        };
        let (old, new) = (snap(100), snap(200));
        assert!(fresher(Some(&new), Some(&old)));
        assert!(!fresher(Some(&old), Some(&new)));
        assert!(fresher(Some(&old), None));
        assert!(!fresher(None, Some(&old)));
    }

    #[test]
    fn the_trend_lays_the_session_bar_over_the_stored_ones() {
        let bars: Vec<DailyBar> = (0..5).map(|d| bar(d, Decimal::from(100 + d))).collect();
        let today = bars[4].session + chrono::Days::new(1);
        // Today's bar, still trading, is appended.
        let live = bar(5, dec!(110));
        let t = trend(&bars, Some(&live), today);
        assert_eq!(t.len(), 6);
        assert_eq!(t.last().unwrap().close, dec!(110));
        assert_eq!(t.first().unwrap().session, "2026-10-01");
        // Before the open the snapshot's bar is the last stored session: it
        // replaces it rather than doubling it.
        let mut last = bar(4, dec!(104));
        last.close = dec!(105);
        let t = trend(&bars, Some(&last), today);
        assert_eq!(t.len(), 5);
        assert_eq!(t.last().unwrap().close, dec!(105));
        // Nothing after today.
        let ahead = bar(9, dec!(1));
        assert_eq!(trend(&bars, Some(&ahead), today).len(), 5);
        assert!(trend(&[], None, today).is_empty());
    }

    #[test]
    fn too_few_bars_is_no_reference() {
        let bars: Vec<DailyBar> = (0..10).map(|d| bar(d, dec!(100))).collect();
        let done = completed(&bars, NaiveDate::from_ymd_opt(2027, 1, 1).unwrap());
        assert!(reference(&done).is_none());
    }

    #[test]
    fn the_clock_is_new_york_and_the_session_share_is_bounded() {
        // 14:30 UTC on 2026-11-30 is 09:30 EST.
        let (d, m) = ny(Utc.with_ymd_and_hms(2026, 11, 30, 14, 30, 0).unwrap());
        assert_eq!(d, NaiveDate::from_ymd_opt(2026, 11, 30).unwrap());
        assert_eq!(m, 9 * 60 + 30);
        assert_eq!(session_elapsed(9 * 60), dec!(0));
        assert_eq!(session_elapsed(12 * 60 + 45), dec!(0.5));
        assert_eq!(session_elapsed(20 * 60), dec!(1));
    }

    #[test]
    fn the_row_measures_from_completed_closes() {
        let bars: Vec<DailyBar> = (0..30).map(|d| bar(d, Decimal::from(100 + d))).collect();
        let today = NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
        let done = completed(&bars, today);
        let r = reference(&done).unwrap();
        let snap = Snapshot {
            symbol: "X".into(),
            last_trade: Some(TradeFacts {
                price: dec!(116),
                size: dec!(1),
                at: Utc.with_ymd_and_hms(2026, 11, 30, 17, 0, 0).unwrap(),
            }),
            quote: None,
            daily: None,
            prev_daily: None,
        };
        let row = row(
            "X",
            "constituent",
            Some(&snap),
            &done,
            Some(&r),
            Some(dec!(-0.5)),
            None,
        );
        assert_eq!(row.prev_close, Some(dec!(129)));
        assert_eq!(row.change_pct, Some(dec!(-10.08)));
        // Five sessions back is the close of 125.
        assert_eq!(row.change_5d_pct, Some(dec!(-7.20)));
        assert_eq!(row.change_20d_pct, Some(dec!(5.45)));
        assert_eq!(row.closes.len(), 20);
        assert_eq!(row.closes.last(), Some(&dec!(129)));
        assert_eq!(row.role, "constituent");
    }

    #[test]
    fn the_day_rolls_at_the_overnight_session() {
        let d = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        assert_eq!(bar_day(d("2026-12-16"), 19 * 60 + 59), d("2026-12-16"));
        assert_eq!(bar_day(d("2026-12-16"), 20 * 60), d("2026-12-17"));
        // From 20:00 the session just closed is a completed one.
        let mut b15 = bar(0, dec!(100));
        b15.session = d("2026-12-15");
        let mut b16 = bar(0, dec!(110));
        b16.session = d("2026-12-16");
        let bars = vec![b15, b16];
        let before = completed(&bars, bar_day(d("2026-12-16"), 19 * 60));
        assert_eq!(before.last().unwrap().close, dec!(100));
        let after = completed(&bars, bar_day(d("2026-12-16"), 21 * 60));
        assert_eq!(after.last().unwrap().close, dec!(110));
    }
}
