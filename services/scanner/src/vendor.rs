//! Everything that talks to the vendor, and the pure decoders it feeds.
//!
//! Two clients because Alpaca splits them: the DATA host answers snapshots,
//! the TRADING host answers the asset list and the market calendar. Both pace
//! outbound calls through `common::rate::RateGate` (LESSONS 4 — pace
//! client-side; an SDK 429-retry hang is worse than waiting for a slot).
//!
//! `parse_snapshots` is pure and separately tested: it is where vendor JSON
//! becomes our numbers, and it is the one place a money value could silently
//! become an f64.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeZone};
use chrono_tz::America::New_York;
use common::rate::RateGate;
use marketdata::decimal::raw_decimal;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::config::{Credentials, ScannerConfig};
use crate::rank::SnapshotFacts;
use crate::universe::Asset;

/// Per-request ceiling. Generous: a 2,000-symbol snapshot measured ~2.5s, and
/// the whole-universe asset list is a single large response.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How old a `dailyBar` may be and still count as a previous close, in
/// calendar days. Five spans a three-day weekend plus a holiday, so a normally
/// traded symbol is never caught; a symbol whose last daily bar predates that
/// is not trading, and its "gap" is the ratio of two frozen prices.
const MAX_REFERENCE_AGE_DAYS: i64 = 5;

/// Defensive bound on pages followed for one volume request. A technical
/// circuit breaker, not a business knob: a vendor that always returned a page
/// token would otherwise loop forever, rate-gated but never finishing, and the
/// scan would stop publishing without failing.
const MAX_VOLUME_PAGES: u32 = 20;

/// How much of a vendor error body to quote in our own error. Enough to name
/// the failure, bounded so a huge HTML error page cannot fill the logs.
const ERROR_EXCERPT: usize = 200;

#[derive(Debug, Deserialize)]
struct RawBar<'a> {
    #[serde(borrow, default)]
    c: Option<&'a RawValue>,
    #[serde(default)]
    v: Option<u64>,
    #[serde(borrow, default)]
    t: Option<&'a str>,
}

#[derive(Debug, Deserialize)]
struct RawTrade<'a> {
    #[serde(borrow, default)]
    p: Option<&'a RawValue>,
}

#[derive(Debug, Deserialize)]
struct RawQuote<'a> {
    #[serde(borrow, default)]
    bp: Option<&'a RawValue>,
    #[serde(borrow, default)]
    ap: Option<&'a RawValue>,
}

#[derive(Debug, Deserialize)]
struct RawSnapshot<'a> {
    #[serde(borrow, default, rename = "dailyBar")]
    daily_bar: Option<RawBar<'a>>,
    #[serde(borrow, default, rename = "prevDailyBar")]
    prev_daily_bar: Option<RawBar<'a>>,
    #[serde(borrow, default, rename = "latestTrade")]
    latest_trade: Option<RawTrade<'a>>,
    #[serde(borrow, default, rename = "latestQuote")]
    latest_quote: Option<RawQuote<'a>>,
}

/// The Eastern calendar date an RFC3339 vendor timestamp falls on.
///
/// Through the tz database, not a fixed offset: Alpaca stamps a daily bar at
/// midnight Eastern, which is 04:00Z in summer and 05:00Z in winter. A
/// hardcoded offset would put half the year's bars on the wrong date and
/// therefore compare every gap against the wrong session.
pub fn et_date(ts: &str) -> Option<NaiveDate> {
    DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.with_timezone(&New_York).date_naive())
}

/// A scalar that will not parse as a decimal is treated as ABSENT, never as
/// zero — optional upstream data fails open (legacy lesson: a snapshot missing
/// its quote block must not block the pipeline), and a zero price would be a
/// fabricated number rather than a missing one.
fn dec(raw: &RawValue) -> Option<Decimal> {
    raw_decimal(raw).ok()
}

/// Decode a snapshots response into per-symbol facts.
///
/// Output is sorted by symbol: the vendor returns a JSON object and a
/// `HashMap` iterates in an arbitrary order, so without this two identical
/// scans could rank tied rows differently.
pub fn parse_snapshots(body: &str, today_et: NaiveDate) -> anyhow::Result<Vec<SnapshotFacts>> {
    let raw: HashMap<String, RawSnapshot> = serde_json::from_str(body)?;
    let mut out: Vec<SnapshotFacts> = raw
        .into_iter()
        .map(|(symbol, s)| facts(symbol, &s, today_et))
        .collect();
    out.sort_by(|a, b| a.symbol.cmp(&b.symbol));
    Ok(out)
}

fn facts(symbol: String, s: &RawSnapshot<'_>, today_et: NaiveDate) -> SnapshotFacts {
    let daily = s.daily_bar.as_ref();
    let prev = s.prev_daily_bar.as_ref();
    SnapshotFacts {
        symbol,
        last: s.latest_trade.as_ref().and_then(|t| t.p).and_then(dec),
        daily_close: daily.and_then(|b| b.c).and_then(dec),
        daily_volume: daily.and_then(|b| b.v),
        // An unstamped or unparseable bar is treated as NOT today's. That is
        // the fail-quiet direction: the reference close then comes from the
        // daily bar itself, so a genuinely-current bar would report a gap near
        // zero. Understating a move hides a row; overstating one would invent
        // a mover that is not there.
        daily_is_today: daily
            .and_then(|b| b.t)
            .and_then(et_date)
            .is_some_and(|d| d == today_et),
        // Absent or unparseable counts as stale: without a dated reference bar
        // there is nothing to measure a gap against, and admitting it would let
        // exactly the rows this guards against onto the board.
        daily_is_stale: daily
            .and_then(|b| b.t)
            .and_then(et_date)
            .is_none_or(|d| (today_et - d).num_days() > MAX_REFERENCE_AGE_DAYS),
        prev_close: prev.and_then(|b| b.c).and_then(dec),
        prev_volume: prev.and_then(|b| b.v),
        bid: s.latest_quote.as_ref().and_then(|q| q.bp).and_then(dec),
        ask: s.latest_quote.as_ref().and_then(|q| q.ap).and_then(dec),
    }
}

/// 04:00 Eastern on `date`, as an RFC3339 UTC instant — the start of the
/// pre-market session, and the lower bound for cumulative session volume.
///
/// Through the tz database: 04:00 ET is 08:00Z in summer and 09:00Z in winter,
/// so a hardcoded offset would start the volume window an hour early or late
/// for months at a time.
pub fn pre_market_open_utc(date: NaiveDate) -> String {
    let et = date.and_hms_opt(4, 0, 0).expect("04:00 is a valid time");
    New_York
        .from_local_datetime(&et)
        // A local time that does not exist (a spring-forward gap) or is
        // ambiguous (autumn fall-back) cannot occur at 04:00 ET — US DST
        // transitions happen at 02:00 — but resolving rather than unwrapping
        // keeps this total.
        .earliest()
        .map(|dt| dt.to_utc().to_rfc3339())
        .unwrap_or_else(|| format!("{date}T08:00:00Z"))
}

#[derive(Debug, Deserialize)]
struct VolBar {
    #[serde(default)]
    v: u64,
}

#[derive(Debug, Deserialize)]
struct BarsBody {
    #[serde(default)]
    bars: HashMap<String, Vec<VolBar>>,
    #[serde(default)]
    next_page_token: Option<String>,
}

/// Accumulate one page of intraday bars into per-symbol cumulative volume,
/// returning the next page token if the vendor said there is more.
///
/// Additive across pages because the vendor paginates *within* a symbol as well
/// as across symbols — a page boundary can fall in the middle of one symbol's
/// bars, so overwriting rather than summing would silently drop volume.
pub fn accumulate_volumes(
    body: &str,
    into: &mut HashMap<String, u64>,
) -> anyhow::Result<Option<String>> {
    let parsed: BarsBody = serde_json::from_str(body)?;
    for (symbol, bars) in parsed.bars {
        let sum: u64 = bars.iter().map(|b| b.v).sum();
        *into.entry(symbol).or_insert(0) += sum;
    }
    Ok(parsed.next_page_token.filter(|t| !t.is_empty()))
}

fn http() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()?)
}

fn excerpt(body: &str) -> String {
    body.chars().take(ERROR_EXCERPT).collect()
}

/// Alpaca market DATA host: snapshots.
pub struct DataClient {
    http: reqwest::Client,
    gate: RateGate,
    base: String,
    feed: String,
    creds: Credentials,
}

impl DataClient {
    pub fn new(cfg: &ScannerConfig, creds: Credentials) -> anyhow::Result<Self> {
        Ok(Self {
            http: http()?,
            gate: RateGate::new(cfg.min_interval),
            base: cfg.data_base.clone(),
            feed: cfg.feed.clone(),
            creds,
        })
    }

    pub async fn snapshots(
        &mut self,
        symbols: &[String],
        today_et: NaiveDate,
    ) -> anyhow::Result<Vec<SnapshotFacts>> {
        self.gate.wait().await;
        let url = format!("{}/v2/stocks/snapshots", self.base);
        let resp = self
            .http
            .get(&url)
            .header("APCA-API-KEY-ID", &self.creds.key_id)
            .header("APCA-API-SECRET-KEY", &self.creds.secret)
            .query(&[("symbols", symbols.join(",")), ("feed", self.feed.clone())])
            .send()
            .await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            anyhow::bail!("snapshots {status}: {}", excerpt(&body));
        }
        parse_snapshots(&body, today_et)
    }

    /// Cumulative volume traded since 04:00 ET today, per symbol.
    ///
    /// Needed because the snapshot cannot supply it: Alpaca's `dailyBar` does
    /// not roll to the current day until the 09:30 open (measured 2026-08-19 at
    /// 08:04 ET), so throughout this scanner's window that bar's volume is
    /// YESTERDAY's total.
    ///
    /// Called with the ranked rows only, not the universe. Measured on
    /// 2026-08-19: 300 symbols was one request, 194 bars, 19KB — where 2,000
    /// symbols already paginated. Hourly bars rather than minute ones for the
    /// same reason: at most six per symbol across the whole window.
    ///
    /// A symbol absent from the result did not trade pre-market, which is the
    /// common case (620 of 2,000 in a measured batch). It is left out of the
    /// map rather than recorded as zero, so the caller can tell "no prints"
    /// from "we did not ask".
    pub async fn session_volumes(
        &mut self,
        symbols: &[String],
        today_et: NaiveDate,
    ) -> anyhow::Result<HashMap<String, u64>> {
        let mut out = HashMap::new();
        if symbols.is_empty() {
            return Ok(out);
        }
        let start = pre_market_open_utc(today_et);
        let joined = symbols.join(",");
        let url = format!("{}/v2/stocks/bars", self.base);
        let mut page: Option<String> = None;

        for _ in 0..MAX_VOLUME_PAGES {
            self.gate.wait().await;
            let mut query = vec![
                ("symbols", joined.clone()),
                ("timeframe", "1Hour".to_string()),
                ("start", start.clone()),
                ("feed", self.feed.clone()),
                ("limit", "10000".to_string()),
            ];
            if let Some(token) = &page {
                query.push(("page_token", token.clone()));
            }
            let resp = self
                .http
                .get(&url)
                .header("APCA-API-KEY-ID", &self.creds.key_id)
                .header("APCA-API-SECRET-KEY", &self.creds.secret)
                .query(&query)
                .send()
                .await?;
            let status = resp.status();
            let body = resp.text().await?;
            if !status.is_success() {
                anyhow::bail!("session volumes {status}: {}", excerpt(&body));
            }
            match accumulate_volumes(&body, &mut out)? {
                Some(next) => page = Some(next),
                None => return Ok(out),
            }
        }
        // Bounded rather than looped forever. Whatever was accumulated is
        // returned: a partial volume figure on some rows beats a scan that
        // never publishes.
        tracing::warn!(
            pages = MAX_VOLUME_PAGES,
            "session volume paging hit its bound; volumes may be incomplete"
        );
        Ok(out)
    }
}

#[derive(Debug, Deserialize)]
struct CalendarDay {
    #[serde(default)]
    #[allow(dead_code)]
    date: String,
}

/// Alpaca TRADING host: the asset list and the market calendar.
pub struct TradingClient {
    http: reqwest::Client,
    gate: RateGate,
    base: String,
    creds: Credentials,
}

impl TradingClient {
    pub fn new(cfg: &ScannerConfig, creds: Credentials) -> anyhow::Result<Self> {
        Ok(Self {
            http: http()?,
            gate: RateGate::new(cfg.min_interval),
            base: cfg.trading_base.clone(),
            creds,
        })
    }

    async fn get(&mut self, path: &str, query: &[(&str, String)]) -> anyhow::Result<String> {
        self.gate.wait().await;
        let resp = self
            .http
            .get(format!("{}{path}", self.base))
            .header("APCA-API-KEY-ID", &self.creds.key_id)
            .header("APCA-API-SECRET-KEY", &self.creds.secret)
            .query(query)
            .send()
            .await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            anyhow::bail!("{path} {status}: {}", excerpt(&body));
        }
        Ok(body)
    }

    pub async fn assets(&mut self) -> anyhow::Result<Vec<Asset>> {
        let body = self
            .get(
                "/v2/assets",
                &[
                    ("status", "active".to_string()),
                    ("asset_class", "us_equity".to_string()),
                ],
            )
            .await?;
        Ok(serde_json::from_str(&body)?)
    }

    /// Whether `date` is a session day.
    ///
    /// The broker clock cannot answer this: `/v2/clock`'s `is_open` is `false`
    /// at 04:00 on an ordinary weekday exactly as it is on Christmas, so a
    /// scanner keyed off it could not tell a holiday from pre-market. The
    /// calendar can, and an empty response is the vendor saying "no session".
    pub async fn is_trading_day(&mut self, date: NaiveDate) -> anyhow::Result<bool> {
        let d = date.format("%Y-%m-%d").to_string();
        let body = self
            .get("/v2/calendar", &[("start", d.clone()), ("end", d)])
            .await?;
        let days: Vec<CalendarDay> = serde_json::from_str(&body)?;
        Ok(!days.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 8, 19).unwrap()
    }

    /// A real response shape, trimmed. Note the money values are JSON NUMBERS,
    /// which is exactly why the decoder goes through `RawValue`.
    const BODY: &str = r#"{
      "AAPL": {
        "dailyBar":     {"c": 310.03, "v": 53629331, "t": "2026-08-19T04:00:00Z"},
        "prevDailyBar": {"c": 305.59, "v": 41000000, "t": "2026-08-18T04:00:00Z"},
        "latestTrade":  {"p": 310.2201},
        "latestQuote":  {"bp": 310.20, "ap": 310.33}
      }
    }"#;

    #[test]
    fn decodes_a_snapshot_into_facts() {
        let facts = parse_snapshots(BODY, today()).unwrap();

        assert_eq!(facts.len(), 1);
        let f = &facts[0];
        assert_eq!(f.symbol, "AAPL");
        assert_eq!(f.last, Some(Decimal::from_str("310.2201").unwrap()));
        assert_eq!(f.prev_close, Some(Decimal::from_str("305.59").unwrap()));
        assert_eq!(f.daily_volume, Some(53_629_331));
        assert!(f.daily_is_today, "bar is stamped with today's ET date");
    }

    /// Money must not round-trip through f64 on the way in. A ~19-significant
    /// digit value is the only kind that can catch it — a real price survives
    /// an f64 round trip and would prove nothing.
    #[test]
    fn a_price_beyond_f64_precision_survives_decoding() {
        let body = r#"{"X": {"latestTrade": {"p": 1234567890123456789}}}"#;

        let facts = parse_snapshots(body, today()).unwrap();

        assert_eq!(
            facts[0].last,
            Some(Decimal::from_str("1234567890123456789").unwrap())
        );
    }

    /// The whole reason [`crate::rank::Reference`] exists: at 01:40 ET the
    /// daily bar is still YESTERDAY's, so it — not `prevDailyBar` — carries
    /// the reference close.
    #[test]
    fn a_daily_bar_stamped_before_today_is_not_todays() {
        let facts = parse_snapshots(BODY, NaiveDate::from_ymd_opt(2026, 8, 20).unwrap()).unwrap();

        assert!(!facts[0].daily_is_today);
    }

    #[test]
    fn missing_blocks_decode_as_absent_rather_than_zero() {
        let body = r#"{"THIN": {"dailyBar": {"c": 1.0, "t": "2026-08-19T04:00:00Z"}}}"#;

        let f = &parse_snapshots(body, today()).unwrap()[0];

        assert_eq!(f.last, None);
        assert_eq!(f.bid, None);
        assert_eq!(f.ask, None);
        assert_eq!(f.prev_close, None);
        assert_eq!(f.daily_volume, None);
    }

    /// Vendors add fields. Rejecting an unknown key would take the scan down
    /// for a change that does not affect it.
    #[test]
    fn unknown_vendor_fields_are_ignored() {
        let body =
            r#"{"X": {"latestTrade": {"p": 5.0, "brandNewField": {"a": 1}}, "somethingElse": 7}}"#;

        let facts = parse_snapshots(body, today()).unwrap();

        assert_eq!(facts[0].last, Some(Decimal::from_str("5.0").unwrap()));
    }

    /// A JSON object has no order, so without an explicit sort two identical
    /// scans could rank tied rows differently.
    #[test]
    fn output_is_sorted_by_symbol_for_determinism() {
        let body = r#"{"ZZZ": {"latestTrade":{"p":1.0}},
                       "AAA": {"latestTrade":{"p":1.0}},
                       "MMM": {"latestTrade":{"p":1.0}}}"#;

        let syms: Vec<_> = parse_snapshots(body, today())
            .unwrap()
            .into_iter()
            .map(|f| f.symbol)
            .collect();

        assert_eq!(syms, vec!["AAA", "MMM", "ZZZ"]);
    }

    #[test]
    fn an_unparseable_price_is_absent_not_zero() {
        let body = r#"{"X": {"latestTrade": {"p": "not-a-number"}}}"#;

        assert_eq!(parse_snapshots(body, today()).unwrap()[0].last, None);
    }

    #[test]
    fn et_date_folds_a_midnight_eastern_stamp_onto_its_own_day() {
        // 04:00Z in summer is midnight EDT on the 19th.
        assert_eq!(
            et_date("2026-08-19T04:00:00Z"),
            NaiveDate::from_ymd_opt(2026, 8, 19)
        );
        // 05:00Z in winter is midnight EST on the 15th.
        assert_eq!(
            et_date("2026-01-15T05:00:00Z"),
            NaiveDate::from_ymd_opt(2026, 1, 15)
        );
    }

    #[test]
    fn a_recent_daily_bar_is_not_stale() {
        let f = &parse_snapshots(BODY, today()).unwrap()[0];

        assert!(!f.daily_is_stale, "yesterday's bar is a valid reference");
    }

    /// The `FIXX` shape: a symbol that stopped trading still answers snapshots
    /// with a long-frozen daily bar.
    #[test]
    fn a_daily_bar_from_weeks_ago_is_stale() {
        let body = r#"{"FIXX": {
            "dailyBar":    {"c": 0.9347, "t": "2026-07-20T04:00:00Z"},
            "latestTrade": {"p": 16.74}
        }}"#;

        let f = &parse_snapshots(body, today()).unwrap()[0];

        assert!(f.daily_is_stale);
    }

    /// A long weekend must not make an ordinary symbol look delisted.
    #[test]
    fn a_bar_from_four_days_ago_is_still_a_valid_reference() {
        let body = r#"{"X": {"dailyBar": {"c": 1.0, "t": "2026-08-15T04:00:00Z"}}}"#;

        let f = &parse_snapshots(body, today()).unwrap()[0];

        assert!(!f.daily_is_stale, "a weekend gap is not staleness");
    }

    #[test]
    fn a_missing_daily_bar_counts_as_stale() {
        let body = r#"{"X": {"latestTrade": {"p": 5.0}}}"#;

        let f = &parse_snapshots(body, today()).unwrap()[0];

        assert!(f.daily_is_stale, "no dated reference bar means no gap");
    }

    #[test]
    fn pre_market_open_is_0400_eastern_in_utc_across_dst() {
        // EDT: 04:00 ET is 08:00Z.
        assert!(
            pre_market_open_utc(NaiveDate::from_ymd_opt(2026, 8, 19).unwrap())
                .starts_with("2026-08-19T08:00:00")
        );
        // EST: 04:00 ET is 09:00Z.
        assert!(
            pre_market_open_utc(NaiveDate::from_ymd_opt(2026, 1, 15).unwrap())
                .starts_with("2026-01-15T09:00:00")
        );
    }

    #[test]
    fn volumes_sum_every_bar_for_a_symbol() {
        let body = r#"{"bars":{"MRNA":[{"v":2942},{"v":194},{"v":1080768}]}}"#;
        let mut acc = HashMap::new();

        let next = accumulate_volumes(body, &mut acc).unwrap();

        assert_eq!(acc.get("MRNA"), Some(&1_083_904));
        assert_eq!(next, None);
    }

    /// The vendor paginates within a symbol as well as across symbols, so a
    /// second page carrying the same ticker must ADD. Overwriting would
    /// silently discard the earlier hours' volume.
    #[test]
    fn volumes_accumulate_across_pages_rather_than_overwrite() {
        let mut acc = HashMap::new();

        let next = accumulate_volumes(
            r#"{"bars":{"AAPL":[{"v":100}]},"next_page_token":"abc"}"#,
            &mut acc,
        )
        .unwrap();
        assert_eq!(next, Some("abc".to_string()));

        accumulate_volumes(r#"{"bars":{"AAPL":[{"v":25}]}}"#, &mut acc).unwrap();

        assert_eq!(acc.get("AAPL"), Some(&125));
    }

    /// Most symbols do not trade pre-market. They are absent from the map, not
    /// zero in it, so the caller can tell "no prints" from "not asked".
    #[test]
    fn a_symbol_with_no_bars_is_absent_rather_than_zero() {
        let mut acc = HashMap::new();

        accumulate_volumes(r#"{"bars":{}}"#, &mut acc).unwrap();

        assert!(acc.is_empty());
    }

    #[test]
    fn an_empty_page_token_is_treated_as_no_more_pages() {
        let mut acc = HashMap::new();

        let next = accumulate_volumes(r#"{"bars":{"X":[{"v":1}]},"next_page_token":""}"#, &mut acc)
            .unwrap();

        assert_eq!(next, None);
    }

    #[test]
    fn a_garbage_body_is_an_error_not_an_empty_scan() {
        assert!(parse_snapshots("not json", today()).is_err());
    }
}
