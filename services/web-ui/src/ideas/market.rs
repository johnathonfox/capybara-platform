//! The market data the agents read for one idea, as the idea screen shows it
//! (operator 2026-10-22: "when it is analysing a stock it would be helpful if
//! the page displayed current news, technical indicators, and a bar chart of
//! current activity"). core-api serves it as the context's `market` view.
//!
//! - **Bars:** idea-scout's daily bars, oldest first, plus the snapshot's
//!   session when it is newer: the chart.
//! - **Indicators:** idea-scout's screener signals (`screener::compute_signals`,
//!   v1), the same numbers the technical analyst read.
//! - **Latest:** the snapshot's last trade and quote.
//! - **News:** the vendor's items, newest first.
//!
//! All of it is what idea-scout gathered at the context's `gathered_at`, not
//! a live feed, and the screen says so. Values stay the decimal strings they
//! arrive as; only the chart turns them into `f64`, at its own boundary
//! (`components::chart`). News is third-party text: it renders as text nodes
//! only, and a URL becomes a link only when it is plain http(s).

use rust_decimal::Decimal;
use serde_json::Value;
use std::str::FromStr;

/// A value as the page prints it: a string as it came, a number in its JSON
/// form. Anything else is absent.
fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn dec(v: &Value) -> Option<Decimal> {
    text(v).and_then(|s| Decimal::from_str(&s).ok())
}

/// One daily bar. `session` is its New York session date (`YYYY-MM-DD`).
#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    pub session: String,
    pub open: String,
    pub high: String,
    pub low: String,
    pub close: String,
    pub volume: String,
}

fn bar(v: &Value) -> Option<Bar> {
    Some(Bar {
        session: text(&v["session"])?,
        open: text(&v["open"])?,
        high: text(&v["high"])?,
        low: text(&v["low"])?,
        close: text(&v["close"])?,
        volume: text(&v["volume"])?,
    })
}

/// The chart's bars: the daily bars in their order (oldest first), and the
/// snapshot's session (`snapshot.daily`, today's so far, or the one just
/// finished) after them when it is a newer session; the same session is
/// replaced by it. A bar missing a field is left out, never zero-filled.
pub fn bars(daily_bars: &Value, snapshot: &Value) -> Vec<Bar> {
    let mut out: Vec<Bar> = daily_bars
        .as_array()
        .map(|a| a.iter().filter_map(bar).collect())
        .unwrap_or_default();
    if let Some(today) = bar(&snapshot["daily"]) {
        match out.last() {
            Some(last) if last.session == today.session => {
                let n = out.len() - 1;
                out[n] = today;
            }
            Some(last) if last.session > today.session => {}
            _ => out.push(today),
        }
    }
    out
}

/// Midnight UTC of a `YYYY-MM-DD` session, in nanoseconds since the epoch:
/// a daily bar's time on the chart. `None` for anything else.
pub fn session_ts_ns(session: &str) -> Option<i64> {
    let mut it = session.split('-');
    let (y, m, d) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some() || y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return None;
    }
    let (y, m, d): (i64, i64, i64) = (y.parse().ok()?, m.parse().ok()?, d.parse().ok()?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days from 1970-01-01 to the civil date (proleptic Gregorian).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days.checked_mul(86_400_000_000_000)
}

/// One technical indicator as the page shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Indicator {
    pub label: &'static str,
    pub value: String,
    /// A conventional reading of the value, when there is one.
    pub reading: Option<&'static str>,
    /// What the number measures.
    pub hint: &'static str,
}

/// Two decimal places for the page; the stored value is unchanged.
fn shown(d: Decimal) -> String {
    d.round_dp(2).normalize().to_string()
}

/// idea-scout's signals, in a fixed order, each named and explained.
/// `insufficient_history` (too few bars for any of them) yields nothing, and
/// so does an absent signal: the screen then says the indicators are missing
/// rather than printing zeros.
pub fn indicators(signals: &Value) -> Vec<Indicator> {
    if signals["insufficient_history"].as_bool() == Some(true) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut push = |label, key: &str, hint, read: fn(Decimal) -> Option<&'static str>| {
        if let Some(d) = dec(&signals[key]) {
            out.push(Indicator {
                label,
                value: shown(d),
                reading: read(d),
                hint,
            });
        }
    };
    push(
        "RSI (14)",
        "rsi_14",
        "Relative strength, 0 to 100. Above 70 is conventionally overbought, below 30 oversold.",
        |d| {
            if d >= Decimal::from(70) {
                Some("overbought")
            } else if d <= Decimal::from(30) {
                Some("oversold")
            } else {
                None
            }
        },
    );
    push(
        "Stochastic %K (14)",
        "stochastic_k",
        "Close within the 14-day range, 0 to 100. Above 80 is conventionally overbought, below 20 oversold.",
        |d| {
            if d >= Decimal::from(80) {
                Some("overbought")
            } else if d <= Decimal::from(20) {
                Some("oversold")
            } else {
                None
            }
        },
    );
    push(
        "MACD − signal",
        "macd_signal",
        "MACD(12, 26) minus its 9-day signal line. Above zero, momentum is rising; below, falling.",
        |d| match d.cmp(&Decimal::ZERO) {
            std::cmp::Ordering::Greater => Some("rising"),
            std::cmp::Ordering::Less => Some("falling"),
            std::cmp::Ordering::Equal => None,
        },
    );
    push(
        "Bollinger position (20)",
        "bollinger_position",
        "Distance from the 20-day average in units of 2σ: 0 is the middle band, ±1 a band.",
        |_| None,
    );
    push(
        "20-day range position",
        "range_position_20",
        "Close within the 20-day high-low range: 0 is the low, 1 the high.",
        |_| None,
    );
    push(
        "Volume vs 20-day average",
        "volume_ratio_20",
        "The latest session's volume as a multiple of its 20-day average.",
        |_| None,
    );
    push(
        "Gap at the open %",
        "gap_pct",
        "The latest session's open against the previous close, in percent.",
        |_| None,
    );
    push(
        "ATR (14) % of price",
        "atr_14_pct",
        "Average true range over 14 days as a percent of the close: a typical day's move.",
        |_| None,
    );
    if let Some(cross) = signals["sma_cross"].as_i64() {
        out.push(Indicator {
            label: "SMA 20/50 cross",
            value: match cross {
                1 => "golden cross".to_string(),
                -1 => "death cross".to_string(),
                _ => "none".to_string(),
            },
            reading: None,
            hint: "The 20-day average crossing the 50-day within the last 5 sessions: above is a golden cross, below a death cross.",
        });
    }
    if let Some(b) = signals["volume_breakout"].as_bool() {
        out.push(Indicator {
            label: "Volume breakout",
            value: if b { "yes" } else { "no" }.to_string(),
            reading: None,
            hint:
                "Volume over 3× its 20-day average with the close within 0.5% of the 20-day high.",
        });
    }
    out
}

/// The snapshot's latest trade and quote.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Latest {
    pub last: Option<String>,
    pub last_at: Option<String>,
    pub bid: Option<String>,
    pub ask: Option<String>,
}

pub fn latest(snapshot: &Value) -> Latest {
    Latest {
        last: text(&snapshot["last_trade"]["price"]),
        last_at: text(&snapshot["last_trade"]["at"]),
        bid: text(&snapshot["quote"]["bid"]),
        ask: text(&snapshot["quote"]["ask"]),
    }
}

/// One news item as the page shows it. Every field is third-party text.
#[derive(Debug, Clone, PartialEq)]
pub struct NewsLine {
    pub headline: String,
    pub publisher: Option<String>,
    pub published_at: Option<String>,
    pub summary: Option<String>,
    /// The item's URL, only when [`safe_link`] accepts it.
    pub link: Option<String>,
}

/// `url` as a link target, or `None`: only an absolute http(s) URL with a
/// host and no whitespace or control characters. Anything else
/// (`javascript:`, `data:`, relative paths) stays unlinked.
pub fn safe_link(url: &str) -> Option<String> {
    let u = url.trim();
    if u.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let lower = u.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    (!host.is_empty()).then(|| u.to_string())
}

/// The news items, newest first. An item without a headline is left out.
pub fn news(items: &Value) -> Vec<NewsLine> {
    let mut out: Vec<NewsLine> = items
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|n| {
                    Some(NewsLine {
                        headline: text(&n["headline"])?,
                        publisher: text(&n["publisher"]),
                        published_at: text(&n["published_at"]),
                        summary: text(&n["summary"]),
                        link: n["url"].as_str().and_then(safe_link),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    // RFC 3339 UTC stamps sort as text; an undated item goes last.
    out.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn b(session: &str, close: &str) -> Value {
        json!({"symbol": "NVDA", "session": session, "open": "1.00", "high": "2.00",
               "low": "0.50", "close": close, "volume": "1200", "vwap": null, "trades": 10})
    }

    #[test]
    fn the_snapshot_session_extends_or_replaces_the_daily_bars() {
        let daily = json!([b("2026-10-20", "1.10"), b("2026-10-21", "1.20")]);
        // A newer session is appended: today's activity so far.
        let got = bars(&daily, &json!({"daily": b("2026-10-22", "1.30")}));
        assert_eq!(got.len(), 3);
        assert_eq!(got[2].session, "2026-10-22");
        // The same session is replaced, never shown twice.
        let got = bars(&daily, &json!({"daily": b("2026-10-21", "1.25")}));
        assert_eq!(got.len(), 2);
        assert_eq!(got[1].close, "1.25");
        // An older one is ignored; no snapshot leaves the bars as they are.
        assert_eq!(
            bars(&daily, &json!({"daily": b("2026-10-19", "9")})).len(),
            2
        );
        assert_eq!(bars(&daily, &Value::Null).len(), 2);
    }

    #[test]
    fn a_bar_missing_a_field_is_left_out_not_zero_filled() {
        let mut broken = b("2026-10-21", "1.20");
        broken["volume"] = Value::Null;
        let got = bars(&json!([b("2026-10-20", "1.10"), broken]), &Value::Null);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].session, "2026-10-20");
        assert!(bars(&Value::Null, &Value::Null).is_empty());
    }

    #[test]
    fn a_session_date_is_midnight_utc_in_nanoseconds() {
        assert_eq!(session_ts_ns("1970-01-01"), Some(0));
        assert_eq!(session_ts_ns("1970-01-02"), Some(86_400_000_000_000));
        // 2026-10-22T00:00:00Z = 1792627200 s.
        assert_eq!(session_ts_ns("2026-10-22"), Some(1_792_627_200_000_000_000));
        // Across a leap day: 2024-03-01 = 1709251200 s.
        assert_eq!(session_ts_ns("2024-03-01"), Some(1_709_251_200_000_000_000));
        for bad in [
            "",
            "2026-10",
            "2026-13-01",
            "2026-10-22T00:00",
            "26-10-22",
            "x-y-z",
        ] {
            assert_eq!(session_ts_ns(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_indicators_are_named_rounded_and_read() {
        let s = json!({
            "rsi_14": "72.4567", "macd_signal": "-0.0312", "volume_ratio_20": "1.5",
            "gap_pct": "0.84", "range_position_20": "0.9", "atr_14_pct": "3.10",
            "bollinger_position": "0.75", "sma_cross": 1, "stochastic_k": "15",
            "volume_breakout": false, "insufficient_history": false
        });
        let got = indicators(&s);
        let find = |l: &str| got.iter().find(|i| i.label == l).unwrap().clone();
        let rsi = find("RSI (14)");
        assert_eq!(
            (rsi.value.as_str(), rsi.reading),
            ("72.46", Some("overbought"))
        );
        assert_eq!(find("Stochastic %K (14)").reading, Some("oversold"));
        assert_eq!(find("MACD − signal").reading, Some("falling"));
        assert_eq!(find("MACD − signal").value, "-0.03");
        assert_eq!(find("Volume vs 20-day average").value, "1.5");
        assert_eq!(find("SMA 20/50 cross").value, "golden cross");
        assert_eq!(find("Volume breakout").value, "no");
        assert_eq!(got.len(), 10);
    }

    #[test]
    fn missing_signals_are_absent_never_zero() {
        // An absent or null signal is left out.
        let got = indicators(&json!({"rsi_14": null, "sma_cross": null, "atr_14_pct": "2"}));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].label, "ATR (14) % of price");
        // Too little history: nothing at all.
        let short = json!({"rsi_14": "50", "insufficient_history": true});
        assert!(indicators(&short).is_empty());
        assert!(indicators(&Value::Null).is_empty());
    }

    #[test]
    fn only_a_plain_http_url_becomes_a_link() {
        assert_eq!(
            safe_link(" https://example.com/a?b=1 ").as_deref(),
            Some("https://example.com/a?b=1")
        );
        assert!(safe_link("HTTP://example.com").is_some());
        for bad in [
            "javascript:alert(1)",
            "JaVaScRiPt:alert(1)",
            "data:text/html,x",
            "/relative/path",
            "//example.com/x",
            "https://",
            "https:///path",
            "https://exa mple.com",
            "https://example.com/\nx",
            "ftp://example.com",
            "",
        ] {
            assert_eq!(safe_link(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn news_is_newest_first_and_links_only_safe_urls() {
        let items = json!([
            {"headline": "old", "published_at": "2026-10-20T12:00:00Z", "url": "https://a.example/1",
             "publisher": "Benzinga", "summary": "s"},
            {"headline": "new", "published_at": "2026-10-22T09:30:00Z", "url": "javascript:alert(1)"},
            {"headline": "", "published_at": "2026-10-22T10:00:00Z"},
            {"headline": "undated"}
        ]);
        let got = news(&items);
        let heads: Vec<&str> = got.iter().map(|n| n.headline.as_str()).collect();
        assert_eq!(heads, ["new", "old", "undated"]);
        assert_eq!(got[0].link, None);
        assert_eq!(got[1].link.as_deref(), Some("https://a.example/1"));
        assert_eq!(got[1].publisher.as_deref(), Some("Benzinga"));
        assert!(news(&Value::Null).is_empty());
    }

    #[test]
    fn the_latest_trade_and_quote_read_from_the_snapshot() {
        let snap = json!({
            "last_trade": {"price": "181.20", "size": "10", "at": "2026-10-22T19:59:58Z"},
            "quote": {"bid": "181.19", "ask": "181.22"}
        });
        let l = latest(&snap);
        assert_eq!(l.last.as_deref(), Some("181.20"));
        assert_eq!(l.last_at.as_deref(), Some("2026-10-22T19:59:58Z"));
        assert_eq!(
            (l.bid.as_deref(), l.ask.as_deref()),
            (Some("181.19"), Some("181.22"))
        );
        assert_eq!(latest(&Value::Null), Latest::default());
    }
}
