//! Trading halts per row (#233), from Nasdaq Trader's public trading-halts
//! RSS (DECISIONS 46: free sources first). The feed lists every US-listed
//! halt Nasdaq knows of, its own and other markets' (NYSE, AMEX, "Non
//! NASDAQ"), from today and any halt still open, however old.
//!
//! One GET a pass (the feed's own `ttl` is one minute). A failed read costs
//! the halt column, never the board: the document says the halts were not
//! read, so "no halt shown" and "not checked" stay apart.
//!
//! Reason codes are Nasdaq's (Trader.aspx?id=TradeHaltCodes); the page shows
//! them as sent and names the common ones in a tooltip.

use chrono::{NaiveDate, NaiveDateTime, TimeZone};
use chrono_tz::America::New_York;
use serde::Serialize;

/// One halt as the feed lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Halt {
    pub symbol: String,
    /// Nasdaq's reason code (`LUDP`, `M`, `T1`, `H11`, ...), empty when the
    /// feed gives none ("reason not available").
    pub code: String,
    pub halted_at_ns: i64,
    /// When trading resumes or resumed, from `ResumptionDate` and
    /// `ResumptionTradeTime`. `None` while the feed names no time.
    pub resumes_at_ns: Option<i64>,
}

/// A row's halt, as the board publishes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HaltView {
    /// `halted` (no resumption yet, or one still ahead) or `resumed`.
    pub state: &'static str,
    /// The latest halt's reason code.
    pub code: String,
    pub halted_at_ns: i64,
    /// When trading resumed, or is due to; `None` when not announced.
    pub resumes_at_ns: Option<i64>,
    /// Halts this New York day, the latest included.
    pub halts_today: u32,
}

/// The text of `<ndaq:{tag}>…</ndaq:{tag}>` in `item`, or `None` for a
/// missing or self-closed (`<ndaq:{tag} />`) element.
fn field(item: &str, tag: &str) -> Option<String> {
    let open = format!("<ndaq:{tag}>");
    let close = format!("</ndaq:{tag}>");
    let start = item.find(&open)? + open.len();
    let end = start + item[start..].find(&close)?;
    let v = unescape(item[start..end].trim());
    (!v.is_empty()).then_some(v)
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// `MM/DD/YYYY` and `HH:MM:SS[.fff]` in New York time, as epoch ns.
fn et_ns(date: &str, time: &str) -> Option<i64> {
    let d = NaiveDate::parse_from_str(date.trim(), "%m/%d/%Y").ok()?;
    let t = chrono::NaiveTime::parse_from_str(time.trim(), "%H:%M:%S%.f").ok()?;
    let local = New_York
        .from_local_datetime(&NaiveDateTime::new(d, t))
        .earliest()?;
    local.timestamp_nanos_opt()
}

/// Every halt the feed lists, and how many items it could not read (no
/// symbol, or a halt date or time that does not parse). Items that cannot
/// be read are counted, not guessed at.
pub fn parse_feed(xml: &str) -> (Vec<Halt>, usize) {
    let mut halts = Vec::new();
    let mut unreadable = 0;
    for chunk in xml.split("<item>").skip(1) {
        let item = chunk.split("</item>").next().unwrap_or(chunk);
        let parsed = (|| {
            let symbol = field(item, "IssueSymbol")?;
            let halted_at_ns = et_ns(&field(item, "HaltDate")?, &field(item, "HaltTime")?)?;
            let resumes_at_ns = match (
                field(item, "ResumptionDate"),
                field(item, "ResumptionTradeTime"),
            ) {
                (Some(d), Some(t)) => et_ns(&d, &t),
                _ => None,
            };
            Some(Halt {
                symbol,
                code: field(item, "ReasonCode").unwrap_or_default(),
                halted_at_ns,
                resumes_at_ns,
            })
        })();
        match parsed {
            Some(h) => halts.push(h),
            None => unreadable += 1,
        }
    }
    (halts, unreadable)
}

fn ny_date(ns: i64) -> NaiveDate {
    New_York.timestamp_nanos(ns).date_naive()
}

/// The halt to show on `symbol`'s row at `now_ns`, or `None`.
///
/// The latest halt decides: still halted when it names no resumption or one
/// still ahead (shown however old it is), resumed when its resumption has
/// passed (shown only if it halted or resumed today, New York time). A
/// symbol's earlier halts today are counted.
pub fn view_for(halts: &[Halt], symbol: &str, now_ns: i64) -> Option<HaltView> {
    let today = ny_date(now_ns);
    let mine: Vec<&Halt> = halts
        .iter()
        .filter(|h| h.symbol == symbol && h.halted_at_ns <= now_ns)
        .collect();
    let latest = mine.iter().max_by_key(|h| h.halted_at_ns)?;
    let halts_today = mine
        .iter()
        .filter(|h| ny_date(h.halted_at_ns) == today)
        .count() as u32;
    let resumed = latest.resumes_at_ns.is_some_and(|t| t <= now_ns);
    if resumed {
        let resumed_today = latest.resumes_at_ns.is_some_and(|t| ny_date(t) == today);
        if !resumed_today && ny_date(latest.halted_at_ns) != today {
            return None;
        }
    }
    Some(HaltView {
        state: if resumed { "resumed" } else { "halted" },
        code: latest.code.clone(),
        halted_at_ns: latest.halted_at_ns,
        resumes_at_ns: latest.resumes_at_ns,
        halts_today,
    })
}

/// Symbols the feed shows halted at `now_ns` (latest halt not yet resumed).
pub fn halted_now(halts: &[Halt], now_ns: i64) -> usize {
    let mut syms: Vec<&str> = halts.iter().map(|h| h.symbol.as_str()).collect();
    syms.sort_unstable();
    syms.dedup();
    syms.into_iter()
        .filter(|s| view_for(halts, s, now_ns).is_some_and(|v| v.state == "halted"))
        .count()
}

/// Read the feed. `url` comes from `SCANNER_HALTS_URL`.
pub async fn fetch(client: &reqwest::Client, url: &str) -> anyhow::Result<Vec<Halt>> {
    let body = client
        .get(url)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let (halts, unreadable) = parse_feed(&body);
    if unreadable > 0 {
        tracing::warn!(unreadable, read = halts.len(), "halts feed: items not read");
    }
    Ok(halts)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = include_str!("../tests/fixtures/nasdaq_halts_2026-12-08.xml");

    fn at(date: &str, time: &str) -> i64 {
        et_ns(date, time).unwrap()
    }

    #[test]
    fn the_captured_feed_reads_every_item() {
        let (halts, unreadable) = parse_feed(FEED);
        assert_eq!(unreadable, 0);
        assert_eq!(halts.len(), 51);
        let veea = halts.iter().find(|h| h.symbol == "VEEA").unwrap();
        assert_eq!(veea.code, "LUDP");
        assert_eq!(veea.halted_at_ns, at("12/07/2026", "15:59:03.846"));
        assert_eq!(veea.resumes_at_ns, Some(at("12/07/2026", "16:00:00")));
        // An open regulatory halt names no resumption.
        let optt = halts.iter().find(|h| h.symbol == "OPTT").unwrap();
        assert_eq!((optt.code.as_str(), optt.resumes_at_ns), ("H11", None));
        // Symbols arrive in the feed's own spelling.
        assert!(halts.iter().any(|h| h.symbol == "SLG$I"));
        assert!(halts.iter().any(|h| h.symbol == "BBAI.W"));
    }

    /// 20:05 ET on 2026-12-07, when the feed was read.
    fn read_at() -> i64 {
        at("12/07/2026", "20:05:01")
    }

    #[test]
    fn a_pause_resumed_today_shows_as_resumed_with_its_count() {
        let (halts, _) = parse_feed(FEED);
        // EQS: three volatility pauses on 12/07 in the fixture.
        let v = view_for(&halts, "EQS", read_at()).unwrap();
        assert_eq!(v.state, "resumed");
        assert_eq!(v.code, "M");
        assert_eq!(v.halts_today, 3);
        assert_eq!(v.halted_at_ns, at("12/07/2026", "10:31:53.473"));
    }

    #[test]
    fn an_open_halt_shows_however_old_it_is() {
        let (halts, _) = parse_feed(FEED);
        let v = view_for(&halts, "SVA", read_at()).unwrap();
        assert_eq!(
            (v.state, v.code.as_str(), v.halts_today),
            ("halted", "T12", 0)
        );
        assert_eq!(v.resumes_at_ns, None);
    }

    #[test]
    fn an_old_resumed_halt_and_an_unlisted_symbol_show_nothing() {
        let (halts, _) = parse_feed(FEED);
        // ABTS halted Sunday 12/06 at 20:55 and resumed 12/07: shown on 12/07…
        let v = view_for(&halts, "ABTS", read_at()).unwrap();
        assert_eq!((v.state, v.halts_today), ("resumed", 0));
        // …but not the day after.
        assert_eq!(view_for(&halts, "ABTS", at("12/08/2026", "12:00:00")), None);
        assert_eq!(view_for(&halts, "AAPL", read_at()), None);
    }

    #[test]
    fn a_resumption_still_ahead_is_still_halted() {
        let (halts, _) = parse_feed(FEED);
        // VEEA paused at 15:59:03.846 and resumed trading at 16:00:00.
        let v = view_for(&halts, "VEEA", at("12/07/2026", "15:59:30")).unwrap();
        assert_eq!(v.state, "halted");
        let v = view_for(&halts, "VEEA", at("12/07/2026", "16:00:01")).unwrap();
        assert_eq!(v.state, "resumed");
    }

    #[test]
    fn halted_now_counts_symbols_not_items() {
        let (halts, _) = parse_feed(FEED);
        // The fixture's open halts: OPTT, BBAI.W, TJGC, HCHL, MAGH, LAWR, PC,
        // EFTY, UCFI, UCFIW, OST, SVA.
        assert_eq!(halted_now(&halts, read_at()), 12);
    }

    #[test]
    fn a_broken_item_is_counted_not_guessed() {
        let xml = "<item><ndaq:IssueSymbol>X</ndaq:IssueSymbol><ndaq:HaltDate>13/45/2026</ndaq:HaltDate><ndaq:HaltTime>10:00:00</ndaq:HaltTime></item><item><ndaq:HaltDate>12/07/2026</ndaq:HaltDate></item>";
        let (halts, unreadable) = parse_feed(xml);
        assert!(halts.is_empty());
        assert_eq!(unreadable, 2);
    }

    #[test]
    fn halt_times_are_new_york_time() {
        // 15:59:03.846 EST is 20:59:03.846Z.
        assert_eq!(at("12/07/2026", "15:59:03.846"), 1_796_677_143_846_000_000);
    }
}
