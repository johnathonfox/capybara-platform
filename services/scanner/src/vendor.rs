//! Everything that talks to the vendor, and the pure decoders it feeds.
//!
//! Two clients because Alpaca splits them: the DATA host answers snapshots
//! and bars, the TRADING host answers the asset list and the market calendar. Both pace
//! outbound calls through `common::rate::RateGate` (LESSONS 4 — pace
//! client-side; an SDK 429-retry hang is worse than waiting for a slot).
//!
//! `parse_snapshots` and `parse_calendar` are pure and separately tested:
//! they are where vendor JSON becomes our numbers and our windows, and the
//! first is the one place a money value could silently become an f64.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, NaiveTime, TimeZone, Timelike};
use chrono_tz::America::New_York;
use common::rate::RateGate;
use marketdata::decimal::raw_decimal;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::config::{Credentials, ScannerConfig};
use crate::rank::{SnapshotFacts, Split};
use crate::universe::Asset;
use crate::{SessionHours, Window};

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

/// Minutes of after-hours read at one-minute resolution before the half-hour
/// bars take over: the first 30-minute bar after the close holds the closing
/// auction (see [`volume_spans`]), so it cannot be used whole.
const AFTER_CLOSE_MINUTE_BARS: u32 = 30;

/// How many days after its ex-date a split may still be processed, so the
/// processing-date range of the splits query reaches it. WLBMF took three
/// (ex 2026-10-16, processed 10-19); a week covers a long weekend beside it.
const SPLIT_PROCESS_LAG_DAYS: i64 = 7;

/// Defensive bound on pages followed for one day's splits, as for volumes:
/// a vendor that always returned a page token would otherwise loop forever.
const MAX_SPLIT_PAGES: u32 = 10;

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
    #[serde(borrow, default)]
    t: Option<&'a str>,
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
        // Absent, unparseable or another day's counts as no trade today, which
        // makes the row unrankable: the fail-quiet direction, as below.
        last_minute_today: s
            .latest_trade
            .as_ref()
            .and_then(|t| t.t)
            .and_then(|ts| et_minute_on(ts, today_et)),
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
        split: None,
    }
}

#[derive(Debug, Deserialize)]
struct RawSplit<'a> {
    #[serde(borrow, default)]
    symbol: Option<&'a str>,
    #[serde(borrow, default)]
    ex_date: Option<&'a str>,
    #[serde(borrow, default)]
    old_rate: Option<&'a RawValue>,
    #[serde(borrow, default)]
    new_rate: Option<&'a RawValue>,
}

#[derive(Debug, Default, Deserialize)]
struct RawSplitGroups<'a> {
    #[serde(borrow, default)]
    reverse_splits: Vec<RawSplit<'a>>,
    #[serde(borrow, default)]
    forward_splits: Vec<RawSplit<'a>>,
}

#[derive(Debug, Deserialize)]
struct RawCorporateActions<'a> {
    #[serde(borrow, default)]
    corporate_actions: RawSplitGroups<'a>,
    #[serde(default)]
    next_page_token: Option<String>,
}

/// One page of `/v1/corporate-actions`: the splits whose ex-date is `ex_date`,
/// by symbol, and the next page's token.
///
/// A split is kept only with its symbol, that ex-date and two positive rates;
/// anything else is dropped, never guessed at. Two different splits for one
/// symbol on one day cannot be told apart, so that symbol is left out
/// (`conflicts`) and its row keeps the vendor's own close.
pub fn parse_splits(
    body: &str,
    ex_date: NaiveDate,
    out: &mut HashMap<String, Split>,
    conflicts: &mut Vec<String>,
) -> anyhow::Result<Option<String>> {
    let raw: RawCorporateActions = serde_json::from_str(body)?;
    let groups = raw.corporate_actions;
    let day = ex_date.format("%Y-%m-%d").to_string();
    for r in groups.reverse_splits.iter().chain(&groups.forward_splits) {
        let (Some(symbol), Some(d)) = (r.symbol, r.ex_date) else {
            continue;
        };
        if d != day {
            continue;
        }
        let rate = |v: Option<&RawValue>| v.and_then(dec).filter(|d| *d > Decimal::ZERO);
        let (Some(old_rate), Some(new_rate)) = (rate(r.old_rate), rate(r.new_rate)) else {
            continue;
        };
        let split = Split { old_rate, new_rate };
        match out.get(symbol) {
            Some(seen) if *seen != split => conflicts.push(symbol.to_string()),
            _ => {
                out.insert(symbol.to_string(), split);
            }
        }
    }
    for c in conflicts.iter() {
        out.remove(c);
    }
    Ok(raw.next_page_token.filter(|t| !t.is_empty()))
}

/// Minutes after midnight Eastern of an RFC3339 vendor timestamp, if it falls
/// on `day`'s Eastern date; `None` for another day or an unparseable stamp.
/// Through the tz database, like [`et_date`].
pub fn et_minute_on(ts: &str, day: NaiveDate) -> Option<u32> {
    let et = DateTime::parse_from_rfc3339(ts)
        .ok()?
        .with_timezone(&New_York);
    (et.date_naive() == day).then(|| et.hour() * 60 + et.minute())
}

/// `minutes` after midnight Eastern on `date`, as an RFC3339 UTC instant —
/// a window's opening, the lower bound for its cumulative volume.
///
/// Through the tz database: 04:00 ET is 08:00Z in summer and 09:00Z in winter,
/// so a hardcoded offset would start the volume window an hour early or late
/// for months at a time.
pub fn et_instant_utc(date: NaiveDate, minutes: u32) -> String {
    let et = date.and_time(NaiveTime::MIN) + chrono::Duration::minutes(i64::from(minutes));
    New_York
        .from_local_datetime(&et)
        // A local time that does not exist (a spring-forward gap) or is
        // ambiguous (autumn fall-back) cannot occur at a session hour — US
        // DST transitions happen at 02:00 — but resolving rather than
        // unwrapping keeps this total.
        .earliest()
        .map(|dt| dt.to_utc().to_rfc3339())
        .unwrap_or_else(|| format!("{}Z", et.format("%Y-%m-%dT%H:%M:%S")))
}

/// One bars request that contributes to a window's volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeSpan {
    pub timeframe: &'static str,
    pub start: String,
    /// Inclusive of a bar STARTING at this instant (measured 2026-10-17:
    /// `end=20:00Z` returned the 20:00 bar), so a span that must stop before
    /// the next one's first bar ends one bar earlier.
    pub end: Option<String>,
}

/// The bars requests whose volumes add up to `window`'s volume on `date`.
///
/// Half-hour bars, which line up with every window's opening (09:30 included:
/// hour bars would start the regular window's volume at 10:00) and keep 300
/// symbols to one page (13 regular bars each, against a 10,000-bar limit).
///
/// After-hours is two requests because **Alpaca's bars stamp the closing
/// auction at 16:00:00**, in the first after-hours bar (measured on
/// 2026-10-16: TSLA's 3,507,935-share closing cross was 3.5M of the 4.6M its
/// bars carried after 16:00, AAPL's 6.0M of 13.5M). That is the regular
/// session's volume, and counting it would show a quiet after-hours name as an
/// active one. So the window reads one-minute bars from the minute after the
/// close to the half hour, then half-hour bars. What that leaves out is the
/// after-hours trading inside the closing minute itself.
///
/// A span that has not started by `now` (minutes after midnight Eastern) is
/// left out: it has no bars yet, and Alpaca refuses a `start` after the
/// default `end`, which is now, with a 400 "end should not be before start"
/// (measured 2026-10-19). Asked for anyway, the half-hour span from 16:30
/// failed every after-hours pass from 16:00 to 16:29, and the whole board went
/// out without volumes for that half hour.
pub fn volume_spans(
    date: NaiveDate,
    hours: &SessionHours,
    window: Window,
    now: u32,
) -> Vec<VolumeSpan> {
    let opens = hours.opens(window);
    let span = |timeframe: &'static str, from: u32, to: Option<u32>| {
        (from <= now).then(|| VolumeSpan {
            timeframe,
            start: et_instant_utc(date, from),
            end: to.map(|m| et_instant_utc(date, m)),
        })
    };
    match window {
        Window::PreMarket | Window::Regular => vec![span("30Min", opens, None)],
        Window::AfterHours => vec![
            span("1Min", opens + 1, Some(opens + AFTER_CLOSE_MINUTE_BARS - 1)),
            span("30Min", opens + AFTER_CLOSE_MINUTE_BARS, None),
        ],
    }
    .into_iter()
    .flatten()
    .collect()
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

pub(crate) fn http() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()?)
}

pub(crate) fn excerpt(body: &str) -> String {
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

    /// Today's splits, by symbol (F-41): Alpaca's corporate actions of type
    /// reverse or forward split, filtered to `ex_date`.
    ///
    /// The endpoint's `start`/`end` select by PROCESSING date, not ex-date
    /// (captured 2026-10-19: a one-day query returned WLBMF, ex-date 10-16,
    /// processed 10-19). A split is processed on or after its ex-date, so
    /// the query runs from `ex_date` over the next [`SPLIT_PROCESS_LAG_DAYS`]
    /// and keeps only those whose ex-date is `ex_date`.
    ///
    /// The snapshot's daily bars are not split-adjusted, so a split's
    /// ex-date otherwise ranks today's post-split price against the
    /// pre-split close ([`crate::rank::adjust_for_split`]).
    pub async fn splits(&mut self, ex_date: NaiveDate) -> anyhow::Result<HashMap<String, Split>> {
        let url = format!("{}/v1/corporate-actions", self.base);
        let start = ex_date.format("%Y-%m-%d").to_string();
        let end = (ex_date + chrono::Duration::days(SPLIT_PROCESS_LAG_DAYS))
            .format("%Y-%m-%d")
            .to_string();
        let mut out = HashMap::new();
        let mut conflicts = Vec::new();
        let mut page: Option<String> = None;
        for _ in 0..MAX_SPLIT_PAGES {
            self.gate.wait().await;
            let mut query = vec![
                ("types", "reverse_split,forward_split".to_string()),
                ("start", start.clone()),
                ("end", end.clone()),
                ("limit", "1000".to_string()),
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
                anyhow::bail!("corporate actions {status}: {}", excerpt(&body));
            }
            match parse_splits(&body, ex_date, &mut out, &mut conflicts)? {
                Some(next) => page = Some(next),
                None => {
                    if !conflicts.is_empty() {
                        tracing::warn!(symbols = ?conflicts, "conflicting splits on one day; left unadjusted");
                    }
                    return Ok(out);
                }
            }
        }
        anyhow::bail!("corporate actions paging hit its bound of {MAX_SPLIT_PAGES} pages")
    }

    /// Cumulative volume traded in a window so far, per symbol: the sum of
    /// every bar in `spans` ([`volume_spans`]).
    ///
    /// Needed because the snapshot cannot supply it: Alpaca's `dailyBar` does
    /// not roll to the current day until the 09:30 open (measured 2026-08-19 at
    /// 08:04 ET), and once it has, its volume is the whole day from 04:00
    /// (measured 2026-10-17), never one window's.
    ///
    /// Called with the ranked rows only, not the universe. Measured on
    /// 2026-08-19: 300 symbols was one request, 194 bars, 19KB — where 2,000
    /// symbols already paginated.
    ///
    /// A symbol absent from the result did not trade in the window, which is
    /// the common case outside the session (620 of 2,000 in a measured
    /// pre-market batch). It is left out of the map rather than recorded as
    /// zero, so the caller can tell "no prints" from "we did not ask".
    pub async fn window_volumes(
        &mut self,
        symbols: &[String],
        spans: &[VolumeSpan],
    ) -> anyhow::Result<HashMap<String, u64>> {
        let mut out = HashMap::new();
        if symbols.is_empty() {
            return Ok(out);
        }
        let joined = symbols.join(",");
        for span in spans {
            self.span_volumes(&joined, span, &mut out).await?;
        }
        Ok(out)
    }

    async fn span_volumes(
        &mut self,
        joined: &str,
        span: &VolumeSpan,
        out: &mut HashMap<String, u64>,
    ) -> anyhow::Result<()> {
        let url = format!("{}/v2/stocks/bars", self.base);
        let mut page: Option<String> = None;

        for _ in 0..MAX_VOLUME_PAGES {
            self.gate.wait().await;
            let mut query = vec![
                ("symbols", joined.to_string()),
                ("timeframe", span.timeframe.to_string()),
                ("start", span.start.clone()),
                ("feed", self.feed.clone()),
                ("limit", "10000".to_string()),
            ];
            if let Some(end) = &span.end {
                query.push(("end", end.clone()));
            }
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
                anyhow::bail!("window volumes {status}: {}", excerpt(&body));
            }
            match accumulate_volumes(&body, out)? {
                Some(next) => page = Some(next),
                None => return Ok(()),
            }
        }
        // Bounded rather than looped forever. Whatever was accumulated is
        // kept: a partial volume figure on some rows beats a scan that never
        // publishes.
        tracing::warn!(
            pages = MAX_VOLUME_PAGES,
            timeframe = span.timeframe,
            "window volume paging hit its bound; volumes may be incomplete"
        );
        Ok(())
    }
}

/// One day of `/v2/calendar`. Regular hours come as `"09:30"`, the extended
/// session as `"0400"` (captured, `tests/fixtures/alpaca/calendar_*.json`).
#[derive(Debug, Deserialize)]
struct CalendarDay<'a> {
    date: &'a str,
    open: &'a str,
    close: &'a str,
    session_open: &'a str,
    session_close: &'a str,
}

/// `"09:30"` or `"0400"` as minutes after midnight. Anything else is `None`.
fn calendar_minutes(t: &str) -> Option<u32> {
    let [h1, h2, m1, m2] = match *t.as_bytes() {
        [h1, h2, b':', m1, m2] | [h1, h2, m1, m2] => [h1, h2, m1, m2],
        _ => return None,
    };
    if ![h1, h2, m1, m2].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let digit = |b: u8| u32::from(b - b'0');
    let (h, m) = (digit(h1) * 10 + digit(h2), digit(m1) * 10 + digit(m2));
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// `date`'s hours from a `/v2/calendar` response, `None` when the calendar
/// has no session that day (a holiday or a weekend is simply absent).
///
/// The entry is matched by its own `date`, not taken as the first: a range
/// query returns several days, and the first is not always the one asked for.
/// Hours that will not parse, or are out of order, are an error rather than a
/// guess: they decide which window a board is published as.
pub fn parse_calendar(body: &str, date: NaiveDate) -> anyhow::Result<Option<SessionHours>> {
    let days: Vec<CalendarDay> = serde_json::from_str(body)?;
    let wanted = date.format("%Y-%m-%d").to_string();
    let Some(day) = days.iter().find(|d| d.date == wanted) else {
        return Ok(None);
    };
    let minutes = |t: &str| {
        calendar_minutes(t)
            .ok_or_else(|| anyhow::anyhow!("calendar {wanted}: unreadable time {t:?}"))
    };
    let hours = SessionHours::new(
        minutes(day.session_open)?,
        minutes(day.open)?,
        minutes(day.close)?,
        minutes(day.session_close)?,
    )
    .ok_or_else(|| anyhow::anyhow!("calendar {wanted}: hours out of order"))?;
    Ok(Some(hours))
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

    /// `date`'s session hours, or `None` when it is not a session day.
    ///
    /// The broker clock cannot answer this: `/v2/clock`'s `is_open` is `false`
    /// at 04:00 on an ordinary weekday exactly as it is on Christmas, so a
    /// scanner keyed off it could not tell a holiday from pre-market. The
    /// calendar can, and it also carries an early close.
    pub async fn session_hours(&mut self, date: NaiveDate) -> anyhow::Result<Option<SessionHours>> {
        let d = date.format("%Y-%m-%d").to_string();
        let body = self
            .get("/v2/calendar", &[("start", d.clone()), ("end", d)])
            .await?;
        parse_calendar(&body, date)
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
        assert_eq!(
            f.last_minute_today, None,
            "a trade with no time is not today's"
        );
    }

    /// The captured end-of-day snapshot: each latest trade's Eastern minute on
    /// its own day (TSLA 19:59:59, SOXL's 20:00:00 official-close print), and
    /// none on Monday, when every one of them is Friday's.
    #[test]
    fn the_latest_trades_time_is_read_on_todays_eastern_date() {
        let body = include_str!("../tests/fixtures/alpaca/snapshots_after_close_2026-10-16.json");
        let minute = |today: NaiveDate, sym: &str| {
            parse_snapshots(body, today)
                .unwrap()
                .into_iter()
                .find(|f| f.symbol == sym)
                .unwrap()
                .last_minute_today
        };
        let friday = NaiveDate::from_ymd_opt(2026, 10, 16).unwrap();
        let monday = NaiveDate::from_ymd_opt(2026, 10, 19).unwrap();

        assert_eq!(minute(friday, "TSLA"), Some(19 * 60 + 59));
        assert_eq!(minute(friday, "SOXL"), Some(20 * 60));
        for sym in ["TSLA", "SOXL", "AAPL", "SPY", "NVDA"] {
            assert_eq!(minute(monday, sym), None, "{sym}");
        }
    }

    /// Through the tz database: 09:30 ET is 13:30Z in summer and 14:30Z in
    /// winter, and 03:59Z is still the previous Eastern day.
    #[test]
    fn a_trade_minute_is_eastern_on_either_side_of_dst() {
        let d = |y, m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap();

        assert_eq!(
            et_minute_on("2026-10-16T13:30:00Z", d(2026, 10, 16)),
            Some(570)
        );
        assert_eq!(
            et_minute_on("2026-01-15T14:30:00Z", d(2026, 1, 15)),
            Some(570)
        );
        assert_eq!(
            et_minute_on("2026-10-17T03:59:00Z", d(2026, 10, 16)),
            Some(1439)
        );
        assert_eq!(et_minute_on("2026-10-17T03:59:00Z", d(2026, 10, 17)), None);
        assert_eq!(et_minute_on("not a time", d(2026, 10, 16)), None);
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
            et_instant_utc(NaiveDate::from_ymd_opt(2026, 8, 19).unwrap(), 240)
                .starts_with("2026-08-19T08:00:00")
        );
        // EST: 04:00 ET is 09:00Z.
        assert!(
            et_instant_utc(NaiveDate::from_ymd_opt(2026, 1, 15).unwrap(), 240)
                .starts_with("2026-01-15T09:00:00")
        );
    }

    fn cal(name: &str) -> &'static str {
        match name {
            "full" => include_str!("../tests/fixtures/alpaca/calendar_2026-10-16.json"),
            "thanksgiving" => {
                include_str!("../tests/fixtures/alpaca/calendar_2026-11-25_2026-11-30.json")
            }
            "christmas_eve" => include_str!("../tests/fixtures/alpaca/calendar_2026-12-24.json"),
            _ => unreachable!(),
        }
    }

    fn ymd(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn a_full_day_reads_as_the_four_standard_times() {
        let h = parse_calendar(cal("full"), ymd(2026, 10, 16))
            .unwrap()
            .unwrap();

        assert_eq!(h, SessionHours::new(240, 570, 960, 1200).unwrap());
    }

    /// The captured Thanksgiving week: the holiday is simply absent, and the
    /// day after it closes at 13:00 with after-hours to 17:00.
    #[test]
    fn a_range_is_matched_by_date_and_an_absent_day_has_no_session() {
        let body = cal("thanksgiving");

        assert_eq!(parse_calendar(body, ymd(2026, 11, 26)).unwrap(), None);
        assert_eq!(
            parse_calendar(body, ymd(2026, 11, 27)).unwrap(),
            SessionHours::new(240, 570, 780, 1020)
        );
        assert_eq!(
            parse_calendar(body, ymd(2026, 11, 30)).unwrap(),
            SessionHours::new(240, 570, 960, 1200),
            "not the first entry: 11-25 is first"
        );
    }

    #[test]
    fn an_early_close_reads_as_one() {
        let h = parse_calendar(cal("christmas_eve"), ymd(2026, 12, 24))
            .unwrap()
            .unwrap();

        assert_eq!(h.opens(Window::AfterHours), 13 * 60);
        assert_eq!(h.window_at(16 * 60 + 59), Some(Window::AfterHours));
        assert_eq!(h.window_at(17 * 60), None);
    }

    /// The hours decide which board a pass publishes, so an unreadable one is
    /// an error, never a default.
    #[test]
    fn unreadable_or_disordered_hours_are_an_error() {
        let d = ymd(2026, 10, 16);
        let day = |open: &str, close: &str| {
            format!(
                r#"[{{"date":"2026-10-16","open":"{open}","close":"{close}","session_open":"0400","session_close":"2000"}}]"#
            )
        };

        assert!(parse_calendar(&day("9:30", "16:00"), d).is_err());
        assert!(parse_calendar(&day("09:30", "16:60"), d).is_err());
        assert!(parse_calendar(&day("09:30", "24:00"), d).is_err());
        assert!(parse_calendar(&day("16:00", "09:30"), d).is_err());
        assert!(parse_calendar(&day("09:30", "0x:00"), d).is_err());
        assert!(parse_calendar(&day("0:930", "16:00"), d).is_err());
        assert!(parse_calendar(&day("+9:30", "16:00"), d).is_err());
        assert!(parse_calendar(r#"[{"date":"2026-10-16"}]"#, d).is_err());
        assert!(parse_calendar(&day("09:30", "16:00"), d).unwrap().is_some());
    }

    #[test]
    fn an_empty_calendar_is_no_session() {
        assert_eq!(parse_calendar("[]", ymd(2026, 10, 17)).unwrap(), None);
    }

    #[test]
    fn pre_market_and_regular_volume_start_at_their_own_opening() {
        let h = SessionHours::new(240, 570, 960, 1200).unwrap();
        let fri = ymd(2026, 10, 16);

        assert_eq!(
            volume_spans(fri, &h, Window::PreMarket, 600),
            vec![VolumeSpan {
                timeframe: "30Min",
                start: "2026-10-16T08:00:00+00:00".into(),
                end: None,
            }]
        );
        assert_eq!(
            volume_spans(fri, &h, Window::Regular, 600),
            vec![VolumeSpan {
                timeframe: "30Min",
                start: "2026-10-16T13:30:00+00:00".into(),
                end: None,
            }]
        );
    }

    /// The closing auction is stamped 16:00:00 and lands in the 16:00 bar. The
    /// after-hours spans start a minute later and meet without overlapping:
    /// the minute bars stop at 16:29 (an `end` takes the bar starting on it),
    /// the half-hour bars start at 16:30.
    #[test]
    fn after_hours_volume_skips_the_closing_minute_and_does_not_overlap() {
        let fri = ymd(2026, 10, 16);
        let full = SessionHours::new(240, 570, 960, 1200).unwrap();

        assert_eq!(
            volume_spans(fri, &full, Window::AfterHours, 17 * 60),
            vec![
                VolumeSpan {
                    timeframe: "1Min",
                    start: "2026-10-16T20:01:00+00:00".into(),
                    end: Some("2026-10-16T20:29:00+00:00".into()),
                },
                VolumeSpan {
                    timeframe: "30Min",
                    start: "2026-10-16T20:30:00+00:00".into(),
                    end: None,
                },
            ]
        );

        // An early close, in EST: the closing minute is 13:00 ET = 18:00Z.
        let early = SessionHours::new(240, 570, 780, 1020).unwrap();
        let spans = volume_spans(ymd(2026, 12, 24), &early, Window::AfterHours, 14 * 60);
        assert_eq!(spans[0].start, "2026-12-24T18:01:00+00:00");
        assert_eq!(spans[1].start, "2026-12-24T18:30:00+00:00");
    }

    /// Alpaca refuses a bars request that starts after now with a 400 "end
    /// should not be before start" (measured 2026-10-19), so a span is asked
    /// for only once it has started.
    #[test]
    fn a_span_that_has_not_started_is_not_asked_for() {
        let fri = ymd(2026, 10, 16);
        let full = SessionHours::new(240, 570, 960, 1200).unwrap();
        let after = |now| -> Vec<&str> {
            volume_spans(fri, &full, Window::AfterHours, now)
                .iter()
                .map(|s| s.timeframe)
                .collect()
        };

        assert!(after(960).is_empty(), "16:00: neither span has started");
        assert_eq!(after(961), vec!["1Min"], "16:01");
        assert_eq!(after(989), vec!["1Min"], "16:29");
        assert_eq!(after(990), vec!["1Min", "30Min"], "16:30");
        // The other windows' one span starts on the window's first minute.
        assert_eq!(volume_spans(fri, &full, Window::PreMarket, 240).len(), 1);
        assert_eq!(volume_spans(fri, &full, Window::Regular, 570).len(), 1);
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

    const SPLITS_DAY: &str =
        include_str!("../tests/fixtures/alpaca/corporate_actions_splits_2026-10-19.json");
    const SPLITS_WEEK: &str = include_str!(
        "../tests/fixtures/alpaca/corporate_actions_splits_2026-10-13_2026-10-20.json"
    );

    fn splits_on(body: &str, day: (i32, u32, u32)) -> (HashMap<String, Split>, Vec<String>) {
        let mut out = HashMap::new();
        let mut conflicts = Vec::new();
        let next = parse_splits(
            body,
            NaiveDate::from_ymd_opt(day.0, day.1, day.2).unwrap(),
            &mut out,
            &mut conflicts,
        )
        .unwrap();
        assert_eq!(next, None);
        (out, conflicts)
    }

    fn one_for(old: u32) -> Split {
        Split {
            old_rate: Decimal::from(old),
            new_rate: Decimal::ONE,
        }
    }

    /// The captured one-day query for 2026-10-19 (F-41). It selects by
    /// processing date, so it also holds WLBMF, whose ex-date was 10-16:
    /// only the six with that ex-date are today's.
    #[test]
    fn todays_splits_are_those_with_todays_ex_date() {
        let (splits, conflicts) = splits_on(SPLITS_DAY, (2026, 10, 19));

        let want: HashMap<String, Split> = [
            ("AMTD", 60),
            ("CAPS", 30),
            ("FRGT", 10),
            ("GP", 5),
            ("INNI", 200),
            ("OBAI", 20),
        ]
        .into_iter()
        .map(|(s, r)| (s.to_string(), one_for(r)))
        .collect();
        assert_eq!(splits, want);
        assert!(conflicts.is_empty());
    }

    /// The captured week: each day sees only its own ex-dates.
    #[test]
    fn a_wider_query_still_keeps_one_ex_date() {
        let (monday, _) = splits_on(SPLITS_WEEK, (2026, 10, 19));
        assert_eq!(monday, splits_on(SPLITS_DAY, (2026, 10, 19)).0);

        let (tuesday, _) = splits_on(SPLITS_WEEK, (2026, 10, 20));
        let mut names: Vec<_> = tuesday.keys().cloned().collect();
        names.sort();
        assert_eq!(names, ["MBRX", "REVB"]);
        assert_eq!(tuesday["REVB"], one_for(7));

        let (friday, _) = splits_on(SPLITS_WEEK, (2026, 10, 16));
        let mut names: Vec<_> = friday.keys().cloned().collect();
        names.sort();
        assert_eq!(names, ["GGLXF", "KNDI", "WLBMF"]);
    }

    /// A rate that is not a positive number is dropped, never guessed at:
    /// that row keeps the vendor's own close.
    #[test]
    fn a_split_without_two_positive_rates_is_dropped() {
        let body = SPLITS_DAY.replace(r#""old_rate":5,"#, r#""old_rate":0,"#);
        let (splits, _) = splits_on(&body, (2026, 10, 19));
        assert!(!splits.contains_key("GP"));
        assert_eq!(splits.len(), 5);
    }

    /// The same split seen twice (two pages, or a re-read) is one split; two
    /// different ones for a symbol on one day cannot be told apart, so that
    /// symbol is left unadjusted and named.
    #[test]
    fn conflicting_splits_for_one_symbol_leave_it_unadjusted() {
        let day = NaiveDate::from_ymd_opt(2026, 10, 19).unwrap();
        let mut out = HashMap::new();
        let mut conflicts = Vec::new();
        parse_splits(SPLITS_DAY, day, &mut out, &mut conflicts).unwrap();
        parse_splits(SPLITS_DAY, day, &mut out, &mut conflicts).unwrap();
        assert_eq!(out.len(), 6);
        assert!(conflicts.is_empty());

        let other = SPLITS_DAY.replace(r#""old_rate":30,"#, r#""old_rate":31,"#);
        parse_splits(&other, day, &mut out, &mut conflicts).unwrap();
        assert!(!out.contains_key("CAPS"));
        assert_eq!(conflicts, ["CAPS"]);
        assert_eq!(out.len(), 5);
    }

    #[test]
    fn a_page_token_is_returned_for_the_next_page() {
        let body = SPLITS_DAY.replace(r#""next_page_token":null"#, r#""next_page_token":"abc""#);
        let mut out = HashMap::new();
        let next = parse_splits(
            &body,
            NaiveDate::from_ymd_opt(2026, 10, 19).unwrap(),
            &mut out,
            &mut Vec::new(),
        )
        .unwrap();
        assert_eq!(next.as_deref(), Some("abc"));
    }

    #[test]
    fn a_garbage_body_is_an_error_not_an_empty_scan() {
        assert!(parse_snapshots("not json", today()).is_err());
    }
}
