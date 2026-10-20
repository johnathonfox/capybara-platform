//! Massive's all-tickers snapshot as the scan's fact source (#228), off unless
//! `SCANNER_MASSIVE_SNAPSHOT=true`.
//!
//! One call answers the whole market (13,285 tickers, 5.6 MB in 0.8 s,
//! measured 2026-10-19 after hours) where Alpaca's snapshots take about
//! seven requests of 2,000 symbols. It replaces those requests only: the
//! universe, the calendar, today's splits and the shown rows' window volume
//! still come from Alpaca. The call itself is `context-sources`'
//! ([`AllTickersSnapshotSource`]), the one crate that may use a Massive
//! client (its `tests/boundary.rs`).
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
//! # What its blocks hold (measured 2026-10-19)
//!
//! `docs/verification/2026-10-19-massive-snapshot.md`; the captures are
//! `context-sources`' fixtures.
//!
//! - `prev_day` is the previous session in every window: Friday's close at
//!   09:21 ET, and after hours the same close Alpaca's `prevDailyBar.c`
//!   carries on all five probed symbols (AAPL 343.46).
//! - `day` is today's session: all zeros before the open, and after the
//!   close its `close` is the close Alpaca's `dailyBar.c` carries (AAPL
//!   342.94, TSLA 368.06, SOXL 98.65, NVDA 217.09, SPY 766.48), not the latest
//!   after-hours trade. So the snapshot maps to [`SnapshotFacts`] in Alpaca's
//!   rolled shape: `daily_is_today` always, the reference close from
//!   `prev_day`.
//! - **`prev_day` is split-adjusted**, Alpaca's bars are not: on AMTD's 1:60
//!   ex-date its previous close was 29.874, Alpaca's 0.4979 × 60, and every
//!   other split that day matched the same way. A split from Massive is
//!   therefore only tagged ([`crate::rank::note_split`]), never rescaled.
//! - The volumes are the whole day's, never one window's (AAPL 34,591,752),
//!   so the window volume still comes from bars for the shown rows. They run
//!   a fraction of a percent under Alpaca's (AAPL's previous session
//!   59,946,369 against 60,151,527).
//! - `prev_day` carries no date. A symbol that resumes after a long halt is
//!   ranked against its last close however old it is, where Alpaca's dated
//!   bar would mark it stale (`daily_is_stale`). It still needs a trade
//!   today to rank at all.
//!
//! Not yet seen on the wire: the last trade and quote, which Starter does not
//! send. They are decoded by massive-rs's own models (the vendor's schema)
//! and their mapping is tested on constructed values. Capturing one on the
//! upgraded plan is the first step of arming (PLAN, #228).

use std::collections::HashSet;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Timelike, Utc};
use chrono_tz::America::New_York;
use context_sources::massive::{Massive, MassiveConfig};
use context_sources::{AllTickersSnapshotSource, MarketSnapshot, TextLimits};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;

use crate::config::{MassiveKey, MassiveSnapshotConfig};
use crate::rank::SnapshotFacts;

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
/// whole market, is no older than `max_age` at `now`.
///
/// The market's newest print and not each symbol's, because a thin symbol's
/// last trade is old on any feed. On a real-time feed some US symbol prints
/// every few seconds in all three windows; on a delayed one none is ever
/// under the delay.
pub fn check_real_time(
    snaps: &[MarketSnapshot],
    now: DateTime<Utc>,
    max_age: Duration,
) -> Result<(), Refusal> {
    let newest = snaps
        .iter()
        .filter_map(|s| Some(s.last_trade.as_ref()?.at))
        .max()
        .ok_or(Refusal::NoTrades)?;
    let age = now - newest;
    if age > chrono::Duration::from_std(max_age).unwrap_or(chrono::Duration::MAX) {
        return Err(Refusal::Delayed {
            age_secs: age.num_seconds(),
        });
    }
    Ok(())
}

/// Minutes after midnight Eastern of `at`, if it falls on `day`'s Eastern
/// date. Through the tz database, like [`crate::vendor::et_minute_on`].
fn et_minute_on(at: DateTime<Utc>, day: NaiveDate) -> Option<u32> {
    let et = at.with_timezone(&New_York);
    (et.date_naive() == day).then(|| et.hour() * 60 + et.minute())
}

/// A volume as whole shares. Massive's previous-session volume is a
/// fraction; a negative or unrepresentable one is absent.
fn shares(v: Decimal) -> Option<u64> {
    v.round().to_u64()
}

/// The facts for the symbols in `wanted`, sorted by symbol (a stable order,
/// as for Alpaca's). Tickers outside `wanted` (the warrants, units and rights
/// the universe leaves out, OTC names) are dropped here, so the board's
/// universe stays Alpaca's.
pub fn facts(
    snaps: Vec<MarketSnapshot>,
    wanted: &HashSet<&str>,
    today_et: NaiveDate,
) -> Vec<SnapshotFacts> {
    let mut out: Vec<SnapshotFacts> = snaps
        .into_iter()
        .filter(|s| wanted.contains(s.symbol.as_str()))
        .map(|s| to_facts(s, today_et))
        .collect();
    out.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    out
}

fn to_facts(s: MarketSnapshot, today_et: NaiveDate) -> SnapshotFacts {
    SnapshotFacts {
        last: s.last_trade.as_ref().map(|t| t.price),
        last_minute_today: s
            .last_trade
            .as_ref()
            .and_then(|t| et_minute_on(t.at, today_et)),
        // Zero before the open; `row_from` reads it only after hours, and
        // never a zero close.
        daily_close: s.day.as_ref().map(|b| b.close),
        daily_volume: s.day.as_ref().and_then(|b| shares(b.volume)),
        daily_is_today: true,
        daily_is_stale: false,
        prev_close: s.prev_day.as_ref().map(|b| b.close),
        prev_volume: s.prev_day.as_ref().and_then(|b| shares(b.volume)),
        bid: s.quote.as_ref().map(|q| q.bid),
        ask: s.quote.as_ref().map(|q| q.ask),
        split: None,
        symbol: s.symbol,
    }
}

/// The one snapshot call a pass, through `context-sources`.
pub struct MassiveClient {
    source: Massive,
    pub max_age: Duration,
}

impl MassiveClient {
    pub fn new(cfg: &MassiveSnapshotConfig, key: MassiveKey) -> anyhow::Result<Self> {
        let source = Massive::new(&MassiveConfig {
            api_key: key.0,
            base_url: cfg.base.clone(),
            // One request a pass, a pass a minute: the scan interval paces it.
            min_interval: Duration::ZERO,
            // This reads no free text, but the adapter takes limits.
            text: TextLimits {
                headline_chars: 200,
                summary_chars: 600,
            },
        })?;
        Ok(Self {
            source,
            max_age: cfg.max_age,
        })
    }

    pub async fn snapshot(&self) -> anyhow::Result<Vec<MarketSnapshot>> {
        Ok(self.source.all_tickers().await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use context_sources::fixtures::market_snapshot;
    use context_sources::{QuoteFacts, TradeFacts};
    use rust_decimal_macros::dec;

    fn mon() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, 19).unwrap()
    }

    fn one(which: &str, symbol: &str) -> SnapshotFacts {
        let wanted: HashSet<&str> = [symbol].into();
        facts(market_snapshot(which), &wanted, mon()).pop().unwrap()
    }

    /// 2026-10-19 at 18:44 ET, real Starter body: `day.close` is the close
    /// Alpaca's `dailyBar.c` carried in the same probe, `prev_day.close`
    /// Friday's, and a fractional volume becomes whole shares.
    #[test]
    fn the_after_close_capture_maps_to_alpacas_closes() {
        let aapl = one("after_close", "AAPL");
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
            facts(market_snapshot("after_close"), &none, mon()).is_empty(),
            "nothing is wanted, nothing is kept"
        );
    }

    /// 09:21 ET: `day` is all zeros before the open, and `prev_day` is
    /// Friday's session, so the reference close is Friday's.
    #[test]
    fn before_the_open_the_reference_is_the_previous_session() {
        let soxl = one("premarket", "SOXL");
        assert_eq!(soxl.prev_close, Some(dec!(93.67)));
        assert_eq!(soxl.daily_close, Some(Decimal::ZERO));
        assert_eq!(soxl.daily_volume, Some(0));
    }

    /// AMTD's 1:60 ex-date: Massive's previous close is already on today's
    /// basis (Alpaca's unadjusted 0.4979 × 60), and it is passed on unscaled.
    #[test]
    fn a_split_ex_date_capture_carries_an_adjusted_previous_close() {
        let amtd = one("split_exdate", "AMTD");
        assert_eq!(amtd.prev_close, Some(dec!(29.874)));
        assert_eq!(amtd.prev_volume, Some(5_683));
        assert_eq!(amtd.split, None, "tagged by the caller, never here");
    }

    /// Every captured Starter body is refused: the plan sends no trades.
    #[test]
    fn a_starter_snapshot_is_refused() {
        let now = DateTime::from_timestamp(1_792_449_000, 0).unwrap();
        for which in ["premarket", "after_close", "split_exdate"] {
            let snaps = market_snapshot(which);
            assert_eq!(snaps.len(), 5);
            assert_eq!(
                check_real_time(&snaps, now, Duration::from_secs(120)),
                Err(Refusal::NoTrades)
            );
        }
        assert_eq!(
            check_real_time(&[], now, Duration::from_secs(120)),
            Err(Refusal::NoTrades)
        );
    }

    fn traded(symbol: &str, price: Decimal, at: DateTime<Utc>) -> MarketSnapshot {
        MarketSnapshot {
            symbol: symbol.to_string(),
            last_trade: Some(TradeFacts {
                price,
                size: dec!(100),
                at,
            }),
            quote: None,
            day: None,
            prev_day: None,
        }
    }

    /// 2026-10-19T20:49:00Z, 16:49 ET.
    fn ah() -> DateTime<Utc> {
        DateTime::from_timestamp(1_792_442_940, 0).unwrap()
    }

    fn secs(n: i64) -> chrono::Duration {
        chrono::Duration::seconds(n)
    }

    /// The market's newest print decides, not each symbol's: one fresh trade
    /// among stale ones passes, and the boundary is inclusive.
    #[test]
    fn real_time_is_the_newest_print_in_the_market() {
        let max = Duration::from_secs(120);
        let snaps = vec![
            traded("THIN", dec!(1), ah() - secs(3_600)),
            traded("AAPL", dec!(342.86), ah() - secs(5)),
        ];
        assert_eq!(check_real_time(&snaps, ah(), max), Ok(()));
        assert_eq!(
            check_real_time(&snaps[..1], ah(), max),
            Err(Refusal::Delayed { age_secs: 3_600 })
        );
        let edge = vec![traded("AAPL", dec!(1), ah() - secs(120))];
        assert_eq!(check_real_time(&edge, ah(), max), Ok(()));
        assert_eq!(
            check_real_time(&edge, ah() + secs(1), max),
            Err(Refusal::Delayed { age_secs: 121 })
        );
    }

    /// A 15-minute-delayed plan that did carry trades would still be refused.
    #[test]
    fn a_delayed_feed_with_trades_is_refused() {
        let snaps = vec![traded("AAPL", dec!(342.84), ah() - secs(16 * 60))];
        let r = check_real_time(&snaps, ah(), Duration::from_secs(120));
        assert_eq!(r, Err(Refusal::Delayed { age_secs: 960 }));
        assert_eq!(r.unwrap_err().reason(), "delayed");
    }

    /// The last trade and its minute (Eastern, today only), and the quote.
    #[test]
    fn a_real_time_snapshot_maps_its_trade_and_quote() {
        let mut s = traded("AAPL", dec!(342.86), ah());
        s.quote = Some(QuoteFacts {
            bid: dec!(342.8),
            ask: dec!(343.1),
            bid_size: dec!(80),
            ask_size: dec!(840),
            at: ah(),
        });
        let wanted: HashSet<&str> = ["AAPL"].into();
        let f = facts(vec![s], &wanted, mon()).pop().unwrap();
        assert_eq!(f.last, Some(dec!(342.86)));
        assert_eq!(f.last_minute_today, Some(16 * 60 + 49));
        assert_eq!((f.bid, f.ask), (Some(dec!(342.8)), Some(dec!(343.1))));

        // Friday's trade on Monday is no trade today.
        let friday = traded("AAPL", dec!(342.62), ah() - secs(3 * 86_400));
        let f = facts(vec![friday], &wanted, mon()).pop().unwrap();
        assert_eq!(f.last_minute_today, None);
    }

    /// Only the universe's symbols are kept, sorted.
    #[test]
    fn only_wanted_symbols_are_kept_in_order() {
        let snaps = vec![
            traded("TSLA", dec!(1), ah()),
            traded("ZKPU", dec!(1), ah()),
            traded("AAPL", dec!(1), ah()),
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
        let at = |s: i64| DateTime::from_timestamp(s, 0).unwrap();
        // 13:21Z is 09:21 ET in October (EDT).
        assert_eq!(et_minute_on(at(1_792_416_060), mon()), Some(9 * 60 + 21));
        // 03:59 ET on the 19th is still the 19th; 23:59 ET the 18th is not.
        assert_eq!(et_minute_on(at(1_792_396_740), mon()), Some(3 * 60 + 59));
        assert_eq!(et_minute_on(at(1_792_382_340), mon()), None);
    }
}
