//! Massive's all-tickers snapshot as the scan's fact source (#228), off unless
//! `SCANNER_MASSIVE_SNAPSHOT=true`.
//!
//! One call answers the whole market (13,285 tickers, 5.6 MB in 0.8 s,
//! measured 2026-10-19 after hours) where Alpaca's snapshots take about
//! seven requests of 2,000 symbols. It replaces those requests only: the
//! universe, the calendar, today's splits and the shown rows' window volume
//! still come from Alpaca.
//!
//! # Why it is off
//!
//! On the operator's plan (Stocks Starter) the snapshot is 15 minutes delayed
//! and carries no trades or quotes: the newest minute bar of any ticker was
//! 16.3 minutes old at 09:21 ET and 16.4 at 16:49 ET on 2026-10-19, and no
//! ticker had `lastTrade` or `lastQuote` (paper-run `massive-snapshot`). A
//! board ranked from it would be a quarter of an hour old, so real time needs
//! Stocks Advanced. Until that upgrade the flag stays unset. Armed anyway,
//! [`check_real_time`] refuses a snapshot with no trades or a stale newest
//! trade, and the pass falls back to Alpaca: on a delayed plan the flag costs
//! one wasted call a pass, never a stale board.
//!
//! # What its blocks hold (measured 2026-10-19, `tests/fixtures/massive`)
//!
//! - `prevDay` is the previous session in every window: Friday's close at
//!   09:21 ET, and after hours the same close Alpaca's `prevDailyBar.c`
//!   carries on all five probed symbols (AAPL 343.46).
//! - `day` is today's session: all zeros before the open, and after the
//!   close its `c` is the close Alpaca's `dailyBar.c` carries (AAPL 342.94,
//!   TSLA 368.06, SOXL 98.65, NVDA 217.09, SPY 766.48), not the latest
//!   after-hours trade. So the snapshot maps to [`SnapshotFacts`] in Alpaca's
//!   rolled shape: `daily_is_today` always, the reference close from
//!   `prevDay`.
//! - **`prevDay` is split-adjusted**, Alpaca's bars are not: on AMTD's 1:60
//!   ex-date its previous close was 29.874, Alpaca's 0.4979 × 60, and every
//!   other split that day matched the same way. A split from Massive is
//!   therefore only tagged ([`crate::rank::note_split`]), never rescaled.
//! - `day.v` and `min.av` are the whole day's accumulated volume, never one
//!   window's (AAPL 34,591,752 in both), so the window volume still comes from
//!   bars for the shown rows. Massive's volumes run a fraction of a percent
//!   under Alpaca's (AAPL's previous session 59,946,369 against 60,151,527).
//! - `prevDay` carries no date. A symbol that resumes after a long halt is
//!   ranked against its last close however old it is, where Alpaca's dated
//!   bar would mark it stale (`daily_is_stale`). It still needs a trade
//!   today to rank at all.
//!
//! Not yet seen on the wire: `lastTrade` and `lastQuote`, which Starter does
//! not send. They are decoded by massive-rs's own models (the vendor's
//! schema) and their mapping is tested on constructed values. Capturing one
//! on the upgraded plan is the first step of arming (PLAN, #228).

use std::collections::HashSet;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Timelike};
use chrono_tz::America::New_York;
use massive::models::snapshot::TickerSnapshot;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::Deserialize;

use crate::config::{MassiveKey, MassiveSnapshotConfig};
use crate::rank::SnapshotFacts;
use crate::vendor::{excerpt, http};

#[derive(Deserialize)]
struct Response {
    #[serde(default)]
    tickers: Option<Vec<TickerSnapshot>>,
}

/// Decode an all-tickers snapshot response. Every money value is read from
/// its raw JSON token as a `Decimal` (massive-rs), including volumes Massive
/// writes in exponent form (`3.4439424e+07`).
pub fn parse_tickers(body: &str) -> anyhow::Result<Vec<TickerSnapshot>> {
    Ok(serde_json::from_str::<Response>(body)?
        .tickers
        .unwrap_or_default())
}

/// Why a snapshot was not used for a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// No ticker carries a last trade: the plan sends none (Starter) or the
    /// snapshot is empty.
    NoTrades,
    /// The newest trade in the whole snapshot is this many seconds old.
    Delayed { age_secs: i64 },
}

impl Refusal {
    /// The metric label.
    pub fn reason(&self) -> &'static str {
        match self {
            Refusal::NoTrades => "no_trades",
            Refusal::Delayed { .. } => "delayed",
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::NoTrades => write!(f, "no ticker carries a last trade (a delayed plan?)"),
            Refusal::Delayed { age_secs } => {
                write!(f, "the newest trade in the snapshot is {age_secs}s old")
            }
        }
    }
}

/// Whether the snapshot is real time: its newest last trade, across the
/// whole market, is no older than `max_age` at `now_ns`.
///
/// The market's newest print and not each symbol's, because a thin symbol's
/// last trade is old on any feed. On a real-time feed some US symbol prints
/// every few seconds in all three windows; on a delayed one none is ever
/// under the delay.
pub fn check_real_time(
    snaps: &[TickerSnapshot],
    now_ns: i64,
    max_age: Duration,
) -> Result<(), Refusal> {
    let newest = snaps
        .iter()
        .filter_map(|s| s.last_trade.as_ref()?.sip_timestamp)
        .max()
        .ok_or(Refusal::NoTrades)?;
    let age_ns = now_ns.saturating_sub(newest);
    if age_ns > i64::try_from(max_age.as_nanos()).unwrap_or(i64::MAX) {
        return Err(Refusal::Delayed {
            age_secs: age_ns / 1_000_000_000,
        });
    }
    Ok(())
}

/// Minutes after midnight Eastern of a nanosecond epoch timestamp, if it
/// falls on `day`'s Eastern date. Through the tz database, like
/// [`crate::vendor::et_minute_on`].
fn et_minute_on_ns(ts_ns: i64, day: NaiveDate) -> Option<u32> {
    let utc = DateTime::from_timestamp(
        ts_ns.div_euclid(1_000_000_000),
        ts_ns.rem_euclid(1_000_000_000) as u32,
    )?;
    let et = utc.with_timezone(&New_York);
    (et.date_naive() == day).then(|| et.hour() * 60 + et.minute())
}

/// A volume as whole shares. Massive sends some as fractions in exponent
/// form (`5.9946368513045e+07`); a negative or unrepresentable one is absent.
fn shares(v: Decimal) -> Option<u64> {
    v.round().to_u64()
}

/// The facts for the symbols in `wanted`, sorted by symbol (a stable order,
/// as for Alpaca's). Tickers outside `wanted` (the warrants, units and rights
/// the universe leaves out, OTC names) are dropped here, so the board's
/// universe stays Alpaca's.
pub fn facts(
    snaps: Vec<TickerSnapshot>,
    wanted: &HashSet<&str>,
    today_et: NaiveDate,
) -> Vec<SnapshotFacts> {
    let mut out: Vec<SnapshotFacts> = snaps
        .into_iter()
        .filter_map(|s| {
            let symbol = s.ticker.clone()?;
            wanted
                .contains(symbol.as_str())
                .then(|| to_facts(symbol, &s, today_et))
        })
        .collect();
    out.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    out
}

fn to_facts(symbol: String, s: &TickerSnapshot, today_et: NaiveDate) -> SnapshotFacts {
    let trade = s.last_trade.as_ref();
    let quote = s.last_quote.as_ref();
    let day = s.day.as_ref();
    let prev = s.prev_day.as_ref();
    SnapshotFacts {
        symbol,
        last: trade.and_then(|t| t.price),
        last_minute_today: trade
            .and_then(|t| t.sip_timestamp)
            .and_then(|ns| et_minute_on_ns(ns, today_et)),
        // Zero before the open; `row_from` reads it only after hours, and
        // never a zero close.
        daily_close: day.and_then(|b| b.close),
        daily_volume: day.and_then(|b| b.volume).and_then(shares),
        daily_is_today: true,
        daily_is_stale: false,
        prev_close: prev.and_then(|b| b.close),
        prev_volume: prev.and_then(|b| b.volume).and_then(shares),
        bid: quote.and_then(|q| q.bid_price),
        ask: quote.and_then(|q| q.ask_price),
        split: None,
    }
}

/// Massive's REST host, for the one snapshot call a pass.
pub struct MassiveClient {
    http: reqwest::Client,
    base: String,
    key: MassiveKey,
    pub max_age: Duration,
}

impl MassiveClient {
    pub fn new(cfg: &MassiveSnapshotConfig, key: MassiveKey) -> anyhow::Result<Self> {
        Ok(Self {
            http: http()?,
            base: cfg.base.trim_end_matches('/').to_string(),
            key,
            max_age: cfg.max_age,
        })
    }

    /// The whole US stock market in one call. Paced by the scan interval
    /// itself: one request a pass, a pass a minute.
    pub async fn snapshot(&self) -> anyhow::Result<Vec<TickerSnapshot>> {
        let url = format!("{}/v2/snapshot/locale/us/markets/stocks/tickers", self.base);
        let resp = self.http.get(&url).bearer_auth(&self.key.0).send().await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            anyhow::bail!("massive snapshot {status}: {}", excerpt(&body));
        }
        parse_tickers(&body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use massive::models::quotes::LastQuote;
    use massive::models::trades::LastTrade;
    use rust_decimal_macros::dec;

    const PREMARKET: &str =
        include_str!("../tests/fixtures/massive/snapshot_premarket_2026-10-19.json");
    const AFTER_CLOSE: &str =
        include_str!("../tests/fixtures/massive/snapshot_after_close_2026-10-19.json");
    const SPLIT_EXDATE: &str =
        include_str!("../tests/fixtures/massive/snapshot_split_exdate_2026-10-19.json");

    fn mon() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, 19).unwrap()
    }

    fn one(body: &str, symbol: &str) -> SnapshotFacts {
        let snaps = parse_tickers(body).unwrap();
        let wanted: HashSet<&str> = [symbol].into();
        facts(snaps, &wanted, mon()).pop().unwrap()
    }

    /// 2026-10-19 at 16:49 ET, real Starter body: `day.c` is the close
    /// Alpaca's `dailyBar.c` carried in the same probe, `prevDay.c` Friday's,
    /// and an exponent-form fractional volume becomes whole shares.
    #[test]
    fn the_after_close_capture_decodes_to_alpacas_closes() {
        let aapl = one(AFTER_CLOSE, "AAPL");
        assert_eq!(aapl.daily_close, Some(dec!(342.94)));
        assert_eq!(aapl.prev_close, Some(dec!(343.46)));
        assert_eq!(aapl.daily_volume, Some(34_591_752));
        assert_eq!(aapl.prev_volume, Some(59_946_369));
        assert!(aapl.daily_is_today && !aapl.daily_is_stale);
        // Starter carries no trades or quotes, so nothing here can rank.
        assert_eq!((aapl.last, aapl.last_minute_today), (None, None));
        assert_eq!((aapl.bid, aapl.ask), (None, None));

        let none = HashSet::new();
        assert!(
            facts(parse_tickers(AFTER_CLOSE).unwrap(), &none, mon()).is_empty(),
            "nothing is wanted, nothing is kept"
        );
    }

    /// 09:21 ET: `day` is all zeros before the open, and `prevDay` is
    /// Friday's session, so the reference close is Friday's.
    #[test]
    fn before_the_open_the_reference_is_the_previous_session() {
        let soxl = one(PREMARKET, "SOXL");
        assert_eq!(soxl.prev_close, Some(dec!(93.67)));
        assert_eq!(soxl.daily_close, Some(Decimal::ZERO));
        assert_eq!(soxl.daily_volume, Some(0));
    }

    /// AMTD's 1:60 ex-date: Massive's previous close is already on today's
    /// basis (Alpaca's unadjusted 0.4979 × 60), and the decoder passes it on
    /// unscaled.
    #[test]
    fn a_split_ex_date_capture_carries_an_adjusted_previous_close() {
        let amtd = one(SPLIT_EXDATE, "AMTD");
        assert_eq!(amtd.prev_close, Some(dec!(29.874)));
        assert_eq!(dec!(0.4979) * dec!(60), dec!(29.874));
        assert_eq!(amtd.prev_volume, Some(5_683));
        assert_eq!(amtd.split, None, "tagged by the caller, never here");
    }

    /// Every captured Starter body is refused: the plan sends no trades.
    #[test]
    fn a_starter_snapshot_is_refused() {
        for body in [PREMARKET, AFTER_CLOSE, SPLIT_EXDATE] {
            let snaps = parse_tickers(body).unwrap();
            assert_eq!(snaps.len(), 5);
            assert_eq!(
                check_real_time(&snaps, 1_792_449_000_000_000_000, Duration::from_secs(120)),
                Err(Refusal::NoTrades)
            );
        }
        assert_eq!(
            check_real_time(&[], 0, Duration::from_secs(120)),
            Err(Refusal::NoTrades)
        );
    }

    fn traded(symbol: &str, price: Decimal, ts_ns: i64) -> TickerSnapshot {
        TickerSnapshot {
            ticker: Some(symbol.to_string()),
            last_trade: Some(LastTrade {
                price: Some(price),
                sip_timestamp: Some(ts_ns),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    // 2026-10-19T20:49:00Z, 16:49 ET.
    const AH: i64 = 1_792_442_940_000_000_000;

    /// The market's newest print decides, not each symbol's: one fresh trade
    /// among stale ones passes, and the boundary is inclusive.
    #[test]
    fn real_time_is_the_newest_print_in_the_market() {
        let max = Duration::from_secs(120);
        let snaps = vec![
            traded("THIN", dec!(1), AH - 3_600_000_000_000),
            traded("AAPL", dec!(342.86), AH - 5_000_000_000),
        ];
        assert_eq!(check_real_time(&snaps, AH, max), Ok(()));
        assert_eq!(
            check_real_time(&snaps[..1], AH, max),
            Err(Refusal::Delayed { age_secs: 3_600 })
        );
        let edge = vec![traded("AAPL", dec!(1), AH - 120_000_000_000)];
        assert_eq!(check_real_time(&edge, AH, max), Ok(()));
        assert_eq!(
            check_real_time(&edge, AH + 1, max),
            Err(Refusal::Delayed { age_secs: 120 })
        );
    }

    /// A 15-minute-delayed plan that did carry trades would still be refused.
    #[test]
    fn a_delayed_feed_with_trades_is_refused() {
        let snaps = vec![traded("AAPL", dec!(342.84), AH - 16 * 60 * 1_000_000_000)];
        let r = check_real_time(&snaps, AH, Duration::from_secs(120));
        assert_eq!(r, Err(Refusal::Delayed { age_secs: 960 }));
        assert_eq!(r.unwrap_err().reason(), "delayed");
    }

    /// The last trade and its minute (Eastern, today only), and the quote.
    #[test]
    fn a_real_time_snapshot_maps_its_trade_and_quote() {
        let mut s = traded("AAPL", dec!(342.86), AH);
        s.last_quote = Some(LastQuote {
            bid_price: Some(dec!(342.8)),
            ask_price: Some(dec!(343.1)),
            ..Default::default()
        });
        let wanted: HashSet<&str> = ["AAPL"].into();
        let f = facts(vec![s], &wanted, mon()).pop().unwrap();
        assert_eq!(f.last, Some(dec!(342.86)));
        assert_eq!(f.last_minute_today, Some(16 * 60 + 49));
        assert_eq!((f.bid, f.ask), (Some(dec!(342.8)), Some(dec!(343.1))));

        // Friday's trade on Monday is no trade today.
        let friday = traded("AAPL", dec!(342.62), AH - 3 * 86_400_000_000_000);
        let f = facts(vec![friday], &wanted, mon()).pop().unwrap();
        assert_eq!(f.last_minute_today, None);
    }

    /// Only the universe's symbols are kept, sorted; a ticker with no name is
    /// dropped.
    #[test]
    fn only_wanted_symbols_are_kept_in_order() {
        let snaps = vec![
            traded("TSLA", dec!(1), AH),
            traded("ZKPU", dec!(1), AH),
            traded("AAPL", dec!(1), AH),
            TickerSnapshot::default(),
        ];
        let wanted: HashSet<&str> = ["AAPL", "TSLA"].into();
        let got: Vec<_> = facts(snaps, &wanted, mon())
            .into_iter()
            .map(|f| f.symbol)
            .collect();
        assert_eq!(got, ["AAPL", "TSLA"]);
    }

    #[test]
    fn eastern_minutes_follow_the_tz_database() {
        // 13:21Z is 09:21 ET in October (EDT).
        assert_eq!(
            et_minute_on_ns(1_792_415_100_000_000_000 + 960_000_000_000, mon()),
            Some(9 * 60 + 21)
        );
        // 03:59 ET on the 19th is still the 19th; 23:59 ET the 18th is not.
        assert_eq!(
            et_minute_on_ns(1_792_396_740_000_000_000, mon()),
            Some(3 * 60 + 59)
        );
        assert_eq!(et_minute_on_ns(1_792_382_340_000_000_000, mon()), None);
    }
}
