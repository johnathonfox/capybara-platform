//! FINRA's daily short-sale volume (operator 2026-11-30: "it's fine to look
//! at the trading volumes, and shorts on the stock"; "look at soxs flows
//! too").
//!
//! FINRA's consolidated file (`CNMSshvolYYYYMMDD.txt`) holds, per symbol,
//! the day's short-sale and total share volume for trades reported to its
//! own facilities (the TRFs and the ADF): off-exchange trades only, not
//! consolidated with the exchanges, and not short interest. It is posted by
//! 6:00pm ET on the trade date. Short-sale volume in a leveraged fund is
//! largely market makers hedging, so it is read against its own recent
//! average, never as a count of bets.
//!
//! The watch fetches today's file after `after_minute_et`, and fills the
//! last `backfill_days` from what core-api does not hold yet, a few files a
//! tick. A day with no file (a weekend, a holiday) is remembered and not
//! asked for again by this process.

use std::collections::{BTreeSet, HashSet};

use chrono::{Duration, NaiveDate};
use contracts::watch::ShortVolumeDay;

use crate::config::ShortVolumeConfig;

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("no file for {0}")]
    Missing(NaiveDate),
    #[error("{0}")]
    Http(String),
    #[error("unreadable file: {0}")]
    Parse(String),
}

/// The rows for `symbols` in one day's file. The first line is a header and
/// the last a record count; a row that is not `Date|Symbol|Short|Exempt|
/// Total|Market` with numbers where they belong is an error, not skipped:
/// a changed layout should stop the feed, not feed it zeros.
pub fn parse(
    text: &str,
    day: NaiveDate,
    symbols: &HashSet<String>,
) -> Result<Vec<ShortVolumeDay>, FetchError> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let header = lines
        .next()
        .ok_or_else(|| FetchError::Parse("empty".into()))?;
    let cols: Vec<&str> = header.split('|').collect();
    let want = [
        "Date",
        "Symbol",
        "ShortVolume",
        "ShortExemptVolume",
        "TotalVolume",
        "Market",
    ];
    if cols.len() != want.len()
        || cols
            .iter()
            .zip(want)
            .any(|(c, w)| !c.replace(' ', "").eq_ignore_ascii_case(w))
    {
        return Err(FetchError::Parse(format!("header {header:?}")));
    }
    let stamp = day.format("%Y%m%d").to_string();
    let mut out = Vec::new();
    for line in lines {
        let f: Vec<&str> = line.split('|').collect();
        if f.len() != 6 {
            // The trailer: a bare record count.
            if f.len() == 1 && f[0].chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            return Err(FetchError::Parse(format!("row {line:?}")));
        }
        if !symbols.contains(f[1]) {
            continue;
        }
        if f[0] != stamp {
            return Err(FetchError::Parse(format!(
                "row dated {} in the file for {stamp}",
                f[0]
            )));
        }
        let n = |s: &str| {
            s.trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|v| v.round() as i64)
                .ok_or_else(|| FetchError::Parse(format!("number {s:?} in {line:?}")))
        };
        out.push(ShortVolumeDay {
            day: day.to_string(),
            symbol: f[1].to_string(),
            short_volume: n(f[2])?,
            short_exempt_volume: n(f[3])?,
            total_volume: n(f[4])?,
        });
    }
    Ok(out)
}

/// The session days to fetch, newest first (the broker's calendar; any
/// weekday when it cannot be read): the last `backfill_days` not held and
/// not known missing, and today only once its file is due.
pub fn wanted(
    today: NaiveDate,
    minute_et: u32,
    cfg: &ShortVolumeConfig,
    held: &BTreeSet<NaiveDate>,
    missing: &BTreeSet<NaiveDate>,
    cal: Option<&crate::calendar::Calendar>,
) -> Vec<NaiveDate> {
    (0..=cfg.backfill_days)
        .map(|i| today - Duration::days(i))
        .filter(|d| crate::calendar::is_session(cal, *d))
        .filter(|d| *d != today || minute_et >= cfg.after_minute_et)
        .filter(|d| !held.contains(d) && !missing.contains(d))
        .take(cfg.per_tick)
        .collect()
}

pub async fn fetch(
    http: &reqwest::Client,
    cfg: &ShortVolumeConfig,
    day: NaiveDate,
    symbols: &HashSet<String>,
) -> Result<Vec<ShortVolumeDay>, FetchError> {
    let url = cfg
        .url_template
        .replace("{date}", &day.format("%Y%m%d").to_string());
    let resp = http
        .get(&url)
        .send()
        .await
        .map_err(|e| FetchError::Http(e.to_string()))?;
    match resp.status().as_u16() {
        200 => {}
        403 | 404 => return Err(FetchError::Missing(day)),
        s => return Err(FetchError::Http(format!("HTTP {s} for {day}"))),
    }
    let text = resp
        .text()
        .await
        .map_err(|e| FetchError::Http(e.to_string()))?;
    parse(&text, day, symbols)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Datelike, Weekday};

    // Captured from FINRA's CDN on the paper host, 2026-12-01 01:37 UTC
    // (paper-run `flows`, CNMSshvol20261130.txt, 550,352 bytes): the header,
    // four of its 12,376 rows, and the trailer, verbatim. Note the
    // fractional share volumes, which FINRA's layout PDF does not mention.
    const FILE: &str = include_str!("../tests/fixtures/finra/CNMSshvol20261130-excerpt.txt");

    fn syms() -> HashSet<String> {
        ["SOXL", "SOXS", "NVDA"]
            .into_iter()
            .map(String::from)
            .collect()
    }

    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 30).unwrap()
    }

    #[test]
    fn the_watched_rows_are_read_and_the_rest_skipped() {
        let rows = parse(FILE, day(), &syms()).unwrap();
        assert_eq!(rows.len(), 3, "AMD is not asked for");
        assert_eq!(rows[0].symbol, "NVDA");
        // 41078857.865975 and 105161076.976305: fractional, rounded.
        assert_eq!(rows[0].short_volume, 41_078_858);
        assert_eq!(rows[0].total_volume, 105_161_077);
        assert_eq!(rows[1].symbol, "SOXL");
        assert_eq!(rows[1].short_exempt_volume, 360_317);
        assert_eq!(rows[2].symbol, "SOXS");
        assert_eq!(rows[2].short_volume, 15_314_063);
    }

    #[test]
    fn a_changed_layout_or_a_wrong_date_is_an_error_not_zeros() {
        let moved = FILE.replace("ShortExemptVolume|", "");
        assert!(parse(&moved, day(), &syms()).is_err());
        let late = FILE.replace("20261130|SOXL", "20261127|SOXL");
        assert!(parse(&late, day(), &syms()).is_err());
        let junk = FILE.replace("40864250.919085", "lots");
        assert!(parse(&junk, day(), &syms()).is_err());
        assert!(parse("", day(), &syms()).is_err());
    }

    #[test]
    fn wanted_skips_weekends_held_and_missing_days_and_waits_for_today() {
        let cfg = ShortVolumeConfig {
            url_template: "x{date}".into(),
            after_minute_et: 18 * 60 + 15,
            backfill_days: 7,
            per_tick: 10,
        };
        // Monday 2026-11-30.
        let mon = day();
        let held: BTreeSet<_> = [mon - Duration::days(3)].into_iter().collect(); // Fri
        let missing: BTreeSet<_> = [mon - Duration::days(4)].into_iter().collect(); // Thu
        let before = wanted(mon, 17 * 60, &cfg, &held, &missing, None);
        assert!(
            !before.contains(&mon),
            "today's file is not due before 18:15"
        );
        assert!(before
            .iter()
            .all(|d| !matches!(d.weekday(), Weekday::Sat | Weekday::Sun)));
        assert!(!before.contains(&(mon - Duration::days(3))));
        assert!(!before.contains(&(mon - Duration::days(4))));
        assert_eq!(before.first(), Some(&(mon - Duration::days(5)))); // Wed
        let after = wanted(mon, 18 * 60 + 20, &cfg, &held, &missing, None);
        assert_eq!(after.first(), Some(&mon));
        let capped = wanted(
            mon,
            18 * 60 + 20,
            &ShortVolumeConfig { per_tick: 2, ..cfg },
            &held,
            &missing,
            None,
        );
        assert_eq!(capped.len(), 2);
    }

    #[test]
    fn wanted_skips_thanksgiving_by_the_calendar() {
        let cfg = ShortVolumeConfig {
            url_template: "x{date}".into(),
            after_minute_et: 18 * 60 + 15,
            backfill_days: 7,
            per_tick: 10,
        };
        let cal = crate::calendar::Calendar {
            from: NaiveDate::from_ymd_opt(2026, 11, 25).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 11, 30).unwrap(),
            days: serde_json::from_str::<Vec<serde_json::Value>>(include_str!(
                "../tests/fixtures/alpaca/calendar_2026-11-25_2026-11-30.json"
            ))
            .unwrap()
            .into_iter()
            .map(|v| contracts::watch::MarketDay {
                date: v["date"].as_str().unwrap().into(),
                open: v["open"].as_str().unwrap().into(),
                close: v["close"].as_str().unwrap().into(),
            })
            .collect(),
        };
        let w = wanted(
            day(),
            17 * 60,
            &cfg,
            &BTreeSet::new(),
            &BTreeSet::new(),
            Some(&cal),
        );
        let thanksgiving = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        assert!(
            !w.contains(&thanksgiving),
            "no file is asked for a holiday: {w:?}"
        );
        assert!(w.contains(&NaiveDate::from_ymd_opt(2026, 11, 27).unwrap()));
        // 11-25 (in range, listed) and 11-24 (outside it, a weekday) both stay.
        assert!(w.contains(&NaiveDate::from_ymd_opt(2026, 11, 25).unwrap()));
        assert!(w.contains(&NaiveDate::from_ymd_opt(2026, 11, 24).unwrap()));
    }
}
