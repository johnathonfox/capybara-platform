//! Pure display logic for the trade-idea screens (DECISIONS 21). No I/O, no
//! Dioxus, so every rule here is unit-tested and runs the same in SSR and
//! WASM.
//!
//! Everything shown comes from core-api's own records: the gate verdict is
//! core-api's re-run, never the runner's claim, and the risk/reward shown is
//! the RECOMPUTED one. The model's stated number appears only next to it, and
//! only to flag a mismatch.
pub mod agents;
pub mod load;
pub mod market;

use rust_decimal::Decimal;
use serde_json::Value;
use std::str::FromStr;

/// `idea_` + 32 lowercase hex: the only ids core-api mints. Checked before an
/// id is spliced into a core-api path, so no input can reshape that path.
pub fn is_idea_id(s: &str) -> bool {
    s.strip_prefix("idea_").is_some_and(|h| {
        h.len() == 32
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// What the operator typed, as core-api will store it: trimmed, uppercased,
/// `NVDA.US` accepted as `NVDA`. `None` if it isn't a US equity symbol.
pub fn normalize_symbol(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_uppercase();
    let s = contracts::registry::equity_symbol_of_id(&s)
        .map(str::to_string)
        .unwrap_or(s);
    contracts::registry::is_equity_symbol(&s).then_some(s)
}

/// What a screen does once an Analyze request comes back. Shared by the
/// Ideas screen's form and the scanner's rows, so both read core-api's answer
/// the same way.
#[derive(Debug, Clone, PartialEq)]
pub enum AnalyzeNext {
    /// Open this idea: a new one, or the open idea the symbol already had.
    Open(String),
    /// core-api refused because the account holds the symbol (409). Analyzing
    /// it anyway is a deliberate second step (`allow_held`), never automatic.
    Held,
    /// Stay, and say this. `true` when nothing went wrong.
    Notice(bool, String),
}

/// Read an Analyze outcome for `symbol`. `Err` is the server function's own
/// failure, already a message.
pub fn after_analyze(
    symbol: &str,
    outcome: Result<crate::api::IdeaActionOutcome, String>,
) -> AnalyzeNext {
    use crate::api::IdeaActionOutcome as O;
    match outcome {
        Ok(O::Ok { id, .. }) if is_idea_id(&id) => AnalyzeNext::Open(id),
        Ok(O::Ok { existing: true, .. }) => {
            AnalyzeNext::Notice(true, format!("{symbol} already has an open idea."))
        }
        Ok(O::Ok { .. }) => AnalyzeNext::Notice(true, format!("{symbol} queued for analysis.")),
        Ok(O::Refused { status: 409, .. }) => AnalyzeNext::Held,
        Ok(O::Refused { message, .. }) => AnalyzeNext::Notice(false, message),
        Ok(O::Unreachable) => AnalyzeNext::Notice(
            false,
            "Could not reach the server. The request MAY have arrived; check the In progress tab on Ideas before trying again.".to_string(),
        ),
        Err(e) => AnalyzeNext::Notice(false, format!("Failed: {e}")),
    }
}

/// The tabs on the Ideas screen, each a set of effective statuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    /// Ready to act on: analyzed, or already opened in the ticket.
    Actionable,
    /// Still being worked: waiting for data or for the committee.
    InProgress,
    /// The committee or the gate said no, or a worker gave up.
    Rejected,
    /// Everything else that is over: expired, dismissed, submitted.
    Closed,
}

pub const TABS: [Tab; 4] = [Tab::Actionable, Tab::InProgress, Tab::Rejected, Tab::Closed];

impl Tab {
    pub fn label(self) -> &'static str {
        match self {
            Tab::Actionable => "Ready",
            Tab::InProgress => "In progress",
            Tab::Rejected => "Rejected",
            Tab::Closed => "Closed",
        }
    }

    /// Whether an idea with this EFFECTIVE status belongs on the tab. An
    /// unknown status lands on In progress rather than vanishing: a status
    /// this build doesn't know should still be visible.
    pub fn contains(self, effective_status: &str) -> bool {
        let tab = match effective_status {
            "analyzed" | "loaded" => Tab::Actionable,
            "rejected" | "failed" => Tab::Rejected,
            "expired" | "dismissed" | "submitted" => Tab::Closed,
            _ => Tab::InProgress,
        };
        tab == self
    }
}

/// The expiry worth showing: only an idea that is still open can expire.
pub fn expiry_cell(effective_status: &str, expires_at: &str) -> String {
    match effective_status {
        "rejected" | "failed" | "submitted" | "expired" | "dismissed" => "—".to_string(),
        _ => utc_minute(expires_at),
    }
}

/// Plain-English status for a badge.
pub fn status_label(effective_status: &str) -> &str {
    match effective_status {
        "pending" => "Queued",
        "gathering" => "Gathering data",
        "ready" => "Waiting for analysis",
        "analyzing" => "Analyzing",
        "analyzed" => "Ready",
        "loaded" => "Opened in ticket",
        "submitted" => "Submitted",
        "rejected" => "Rejected",
        "failed" => "Failed",
        "expired" => "Expired",
        "dismissed" => "Dismissed",
        other => other,
    }
}

/// Tailwind classes for a status badge.
pub fn status_class(effective_status: &str) -> &'static str {
    match effective_status {
        "analyzed" | "loaded" => "bg-emerald-100 text-emerald-800",
        "rejected" | "failed" => "bg-red-100 text-red-800",
        "expired" | "dismissed" => "bg-slate-200 text-slate-600",
        "submitted" => "bg-sky-100 text-sky-800",
        _ => "bg-amber-100 text-amber-800",
    }
}

/// A money cell: the decimal string as it arrived, or an em dash when absent.
/// Never `0`: an unknown price and a zero one mean different things.
pub fn money_cell(v: &Option<String>) -> String {
    v.clone().unwrap_or_else(|| "—".to_string())
}

/// A price level: core-api's column when it set one (analyzed ideas), else
/// the committee's proposed level from the stored idea (rejected ideas keep
/// their idea but not the columns). `field` is `entry`, `stop` or `target`.
pub fn level(column: &Option<String>, idea: &Option<Value>, field: &str) -> String {
    column
        .clone()
        .or_else(|| idea.as_ref()?.get(field)?.as_str().map(str::to_string))
        .unwrap_or_else(|| "—".to_string())
}

/// The recomputed risk/reward from core-api's gate report, to 2 places.
pub fn recomputed_rr(gate: &Option<Value>) -> Option<Decimal> {
    let raw = gate.as_ref()?.get("recomputed")?.get("risk_reward")?;
    decimal_of(raw).map(|d| d.round_dp(2))
}

/// The model's own claimed risk/reward, if it made one.
pub fn stated_rr(idea: &Option<Value>) -> Option<Decimal> {
    let raw = idea.as_ref()?.get("stated_metrics")?.get("risk_reward")?;
    decimal_of(raw)
}

/// Decimals arrive as strings; accept a bare number too rather than hide a
/// value over a formatting difference.
fn decimal_of(v: &Value) -> Option<Decimal> {
    match v {
        Value::String(s) => Decimal::from_str(s).ok(),
        Value::Number(n) => Decimal::from_str(&n.to_string()).ok(),
        _ => None,
    }
}

/// Text fields of the stored idea.
pub fn idea_text(idea: &Option<Value>, field: &str) -> Option<String> {
    idea.as_ref()?
        .get(field)?
        .as_str()
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
}

pub fn idea_list(idea: &Option<Value>, field: &str) -> Vec<String> {
    idea.as_ref()
        .and_then(|i| i.get(field))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The gate's verdict, `"Pass"` or `"Fail"`, if there is a report.
pub fn verdict(gate: &Option<Value>) -> Option<String> {
    gate.as_ref()?.get("verdict")?.as_str().map(str::to_string)
}

/// Gate violations, in words. Serde writes the enum externally tagged: a
/// unit variant is a bare string (`"Hold"`), the rest are one-key objects
/// (`{"RiskRewardBelowFloor": {...}}`). An unknown variant still renders, by
/// name, rather than disappearing.
pub fn violations(gate: &Option<Value>) -> Vec<String> {
    entries(gate, "violations")
        .into_iter()
        .map(describe_violation)
        .collect()
}

/// Gate flags (shown, never failing), in words.
pub fn flags(gate: &Option<Value>) -> Vec<String> {
    entries(gate, "flags")
        .into_iter()
        .map(describe_flag)
        .collect()
}

/// Schema errors when the committee's output wasn't a valid idea at all.
pub fn malformed(gate: &Option<Value>) -> Vec<String> {
    gate.as_ref()
        .and_then(|g| g.get("malformed"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn entries(gate: &Option<Value>, key: &str) -> Vec<(String, Value)> {
    let Some(arr) = gate
        .as_ref()
        .and_then(|g| g.get(key))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| match v {
            Value::String(name) => Some((name.clone(), Value::Null)),
            Value::Object(m) if m.len() == 1 => {
                m.iter().next().map(|(k, v)| (k.clone(), v.clone()))
            }
            _ => None,
        })
        .collect()
}

fn s(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(x)) => x.clone(),
        Some(other) if !other.is_null() => other.to_string(),
        _ => "?".to_string(),
    }
}

fn two_dp(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(decimal_of)
        .map(|d| d.round_dp(2).to_string())
        .unwrap_or_else(|| s(v, k))
}

fn describe_violation((name, v): (String, Value)) -> String {
    match name.as_str() {
        "Hold" => "The committee rated it HOLD: no trade.".into(),
        "MissingLevels" => "Entry, stop or target is missing.".into(),
        "BadGeometry" => "Stop and target are on the wrong side of the entry.".into(),
        "RiskRewardBelowFloor" => format!(
            "Risk/reward {} is below the {} floor.",
            two_dp(&v, "recomputed"),
            two_dp(&v, "floor")
        ),
        "StatedMismatch" => format!(
            "The model claimed risk/reward {}, but the levels give {}.",
            two_dp(&v, "stated"),
            two_dp(&v, "recomputed")
        ),
        "NoReferencePrice" => "No current price to check the entry against.".into(),
        "EntryOutsideBand" => format!(
            "Entry is {}% from the current price; the limit is {}%.",
            two_dp(&v, "distance_pct"),
            two_dp(&v, "band_pct")
        ),
        "BadTickSize" => format!("The {} price has too many decimal places.", s(&v, "field")),
        "RatingDirectionMismatch" => "The rating and the direction disagree.".into(),
        "DirectionHintMismatch" => format!(
            "The scan pointed {}, the committee the other way.",
            s(&v, "hint").to_ascii_lowercase()
        ),
        "ShortNotShortable" => "It's a short, and this stock can't be shorted.".into(),
        "ShortabilityUnknown" => "It's a short, and whether it can be shorted is unknown.".into(),
        "SymbolMismatch" => format!(
            "The committee answered about {}, not {}.",
            s(&v, "got"),
            s(&v, "expected")
        ),
        other => other.to_string(),
    }
}

fn describe_flag((name, v): (String, Value)) -> String {
    match name.as_str() {
        "EarningsWithinHorizon" => format!(
            "Earnings in {} trading days, inside the holding period.",
            s(&v, "days")
        ),
        "EarningsUnknown" => "Next earnings date unknown.".into(),
        "NoEarningsWithin" => format!(
            "No earnings in the next {} trading days (calendar checked), past the holding period.",
            s(&v, "days")
        ),
        "EarningsReported" => format!(
            "Earnings already reported, {} trading days ago: a past catalyst, not upcoming risk.",
            s(&v, "days_ago")
        ),
        "NoiseStop" => format!(
            "Stop is {} away, inside normal daily movement (ATR {}).",
            two_dp(&v, "stop_distance"),
            two_dp(&v, "atr14")
        ),
        other => other.to_string(),
    }
}

/// The idea page's "Last earnings" lines: when the report came out, then its
/// figures against the estimates and the news vendor's sentiment labels on
/// articles since. `None` when the context found no report already out.
pub fn last_earnings(v: &Option<Value>) -> Option<(String, Option<String>)> {
    let last = v.as_ref().filter(|l| l.is_object())?;
    let ev = &last["event"];
    let when = match ev["time"].as_str() {
        Some("before_open") => " before the open",
        Some("after_close") => " after the close",
        Some("during_market") => " during market hours",
        _ => "",
    };
    let head = format!(
        "{}{when}, {} trading days ago",
        s(ev, "date"),
        s(last, "trading_days_ago")
    );
    let figure = |name: &str, actual: &str, est: &str, surprise: &str| {
        let a = ev[actual].as_str()?;
        Some(match (ev[est].as_str(), last[surprise].as_str()) {
            (Some(e), Some(p)) => format!("{name} {a} vs {e} est. ({p}%)"),
            (Some(e), None) => format!("{name} {a} vs {e} est."),
            _ => format!("{name} {a}"),
        })
    };
    let mut parts: Vec<String> = [
        figure("EPS", "eps_actual", "eps_estimate", "eps_surprise_pct"),
        figure(
            "Revenue",
            "revenue_actual",
            "revenue_estimate",
            "revenue_surprise_pct",
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    let news = &last["news_since_report"];
    if news.is_object() {
        parts.push(format!(
            "news since: {} positive, {} neutral, {} negative of {}",
            s(news, "positive"),
            s(news, "neutral"),
            s(news, "negative"),
            s(news, "articles")
        ));
    }
    Some((head, (!parts.is_empty()).then(|| parts.join(" · "))))
}

/// How the latest scan's ideas stand, per tab, in tab order and leaving out
/// empty tabs: what the scan line on the Ideas screen links to.
pub fn scan_tab_counts(ideas: &std::collections::BTreeMap<String, i64>) -> Vec<(Tab, i64)> {
    TABS.iter()
        .map(|&t| {
            let n = ideas
                .iter()
                .filter(|(status, _)| t.contains(status))
                .map(|(_, n)| *n)
                .sum();
            (t, n)
        })
        .filter(|(_, n)| *n > 0)
        .collect()
}

/// "12,601 symbols → 36 ranked → 5 ideas", from whatever the scan recorded.
pub fn scan_funnel(universe: Option<i64>, ranked: Option<i64>, inserted: i64) -> String {
    let mut parts = Vec::new();
    if let Some(u) = universe {
        parts.push(format!("{} symbols", agents::count(u.max(0) as u64)));
    }
    if let Some(r) = ranked {
        parts.push(format!("{} ranked", agents::count(r.max(0) as u64)));
    }
    parts.push(match inserted {
        1 => "1 idea".to_string(),
        n => format!("{n} ideas"),
    });
    parts.join(" → ")
}

/// `2026-10-02T20:00:00Z` -> `2026-10-02 20:00 UTC`. Anything unexpected is
/// shown as it came.
pub fn utc_minute(ts: &str) -> String {
    let t = ts.trim();
    if t.len() >= 16 && t.as_bytes().get(10) == Some(&b'T') {
        format!("{} {} UTC", &t[..10], &t[11..16])
    } else {
        t.to_string()
    }
}

/// The reason a rejected or failed idea gives, in words.
pub fn reason_label(reason: &str) -> String {
    match reason {
        "gate" => "Failed the automatic checks".into(),
        "hold" => "Committee said HOLD".into(),
        "malformed" => "The committee's answer wasn't a valid idea".into(),
        "no_idea" => "The committee produced no idea".into(),
        "not_tradable" => "Not tradable on Alpaca".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_analyze_answer_opens_the_idea_or_says_why_not() {
        use crate::api::IdeaActionOutcome as O;
        let id = format!("idea_{}", "a".repeat(32));
        // New or already open: either way the idea is opened.
        for existing in [false, true] {
            assert_eq!(
                after_analyze(
                    "NVDA",
                    Ok(O::Ok {
                        id: id.clone(),
                        existing
                    })
                ),
                AnalyzeNext::Open(id.clone())
            );
        }
        // An id core-api never mints is not spliced into a route.
        assert_eq!(
            after_analyze(
                "NVDA",
                Ok(O::Ok {
                    id: "../x".into(),
                    existing: false
                })
            ),
            AnalyzeNext::Notice(true, "NVDA queued for analysis.".into())
        );
        assert_eq!(
            after_analyze(
                "NVDA",
                Ok(O::Ok {
                    id: "../x".into(),
                    existing: true
                })
            ),
            AnalyzeNext::Notice(true, "NVDA already has an open idea.".into())
        );
        // Held is its own answer, so a screen can offer "anyway" explicitly.
        let held = O::Refused {
            status: 409,
            message: "you already hold this symbol; send allow_held to analyze it anyway".into(),
        };
        assert_eq!(after_analyze("NVDA", Ok(held)), AnalyzeNext::Held);
        // Any other refusal is core-api's own words.
        let capped = O::Refused {
            status: 429,
            message: "10 analyses requested today; the limit is 10".into(),
        };
        assert_eq!(
            after_analyze("NVDA", Ok(capped)),
            AnalyzeNext::Notice(false, "10 analyses requested today; the limit is 10".into())
        );
        assert!(matches!(
            after_analyze("NVDA", Ok(O::Unreachable)),
            AnalyzeNext::Notice(false, m) if m.contains("MAY have arrived")
        ));
        assert_eq!(
            after_analyze("NVDA", Err("boom".into())),
            AnalyzeNext::Notice(false, "Failed: boom".into())
        );
    }

    #[test]
    fn the_scan_line_counts_per_tab_and_reads_as_a_funnel() {
        let mut ideas = std::collections::BTreeMap::new();
        ideas.insert("rejected".to_string(), 4);
        ideas.insert("failed".to_string(), 1);
        ideas.insert("analyzing".to_string(), 2);
        assert_eq!(
            scan_tab_counts(&ideas),
            vec![(Tab::InProgress, 2), (Tab::Rejected, 5)]
        );
        assert!(scan_tab_counts(&Default::default()).is_empty());
        assert_eq!(
            scan_funnel(Some(12_601), Some(36), 5),
            "12,601 symbols → 36 ranked → 5 ideas"
        );
        assert_eq!(scan_funnel(None, None, 1), "1 idea");
    }

    #[test]
    fn ids_must_be_ones_core_api_minted() {
        assert!(is_idea_id("idea_0123456789abcdef0123456789abcdef"));
        assert!(!is_idea_id("idea_0123456789ABCDEF0123456789abcdef"));
        assert!(!is_idea_id("idea_../../admin/panic"));
        assert!(!is_idea_id(""));
    }

    #[test]
    fn symbols_normalize_like_core_api() {
        assert_eq!(normalize_symbol(" nvda ").as_deref(), Some("NVDA"));
        assert_eq!(normalize_symbol("brk.b.us").as_deref(), Some("BRK.B"));
        assert_eq!(normalize_symbol("BTC/USD"), None);
        assert_eq!(normalize_symbol(""), None);
    }

    #[test]
    fn every_status_lands_on_exactly_one_tab() {
        for st in [
            "pending",
            "gathering",
            "ready",
            "analyzing",
            "analyzed",
            "loaded",
            "submitted",
            "rejected",
            "failed",
            "expired",
            "dismissed",
            "something_new",
        ] {
            assert_eq!(TABS.iter().filter(|t| t.contains(st)).count(), 1, "{st}");
        }
        assert!(Tab::InProgress.contains("something_new"));
    }

    fn gate() -> Option<Value> {
        Some(json!({
            "verdict": "Fail",
            "recomputed": {"risk_per_share": "4", "reward_per_share": "8", "risk_reward": "2.0000", "entry_distance_pct": "0.5"},
            "violations": [
                "Hold",
                {"StatedMismatch": {"stated": "4.0", "recomputed": "2.0000"}},
                {"EntryOutsideBand": {"distance_pct": "7.3456", "band_pct": "5"}},
                {"SomethingNew": {"x": 1}}
            ],
            "flags": ["EarningsUnknown", {"EarningsWithinHorizon": {"days": 3}}]
        }))
    }

    #[test]
    fn a_report_already_out_reads_as_figures_and_labels() {
        assert_eq!(last_earnings(&None), None);
        assert_eq!(last_earnings(&Some(Value::Null)), None);
        let v = Some(json!({
            "event": {"date": "2026-10-27", "time": "before_open",
                      "eps_actual": "0.12", "eps_estimate": "0.09",
                      "revenue_actual": null, "revenue_estimate": "900000000"},
            "trading_days_ago": 1,
            "eps_surprise_pct": "33.3",
            "news_since_report": {"articles": 6, "positive": 5, "neutral": 1, "negative": 0, "unlabeled": 0}
        }));
        assert_eq!(
            last_earnings(&v),
            Some((
                "2026-10-27 before the open, 1 trading days ago".into(),
                Some("EPS 0.12 vs 0.09 est. (33.3%) · news since: 5 positive, 1 neutral, 0 negative of 6".into())
            ))
        );
        assert_eq!(
            describe_flag(("EarningsReported".into(), json!({"days_ago": 1}))),
            "Earnings already reported, 1 trading days ago: a past catalyst, not upcoming risk."
        );
    }

    #[test]
    fn the_recomputed_number_is_shown_and_the_claim_only_beside_it() {
        assert_eq!(recomputed_rr(&gate()), Some(Decimal::from(2)));
        let idea = Some(json!({"stated_metrics": {"risk_reward": "4.0"}}));
        assert_eq!(stated_rr(&idea), Some(Decimal::from(4)));
        assert_eq!(recomputed_rr(&None), None);
        assert_eq!(stated_rr(&Some(json!({}))), None);
    }

    #[test]
    fn violations_and_flags_render_in_words_and_unknowns_survive() {
        let v = violations(&gate());
        assert_eq!(v[0], "The committee rated it HOLD: no trade.");
        assert_eq!(
            v[1],
            "The model claimed risk/reward 4.0, but the levels give 2.00."
        );
        assert_eq!(
            v[2],
            "Entry is 7.35% from the current price; the limit is 5%."
        );
        assert_eq!(v[3], "SomethingNew");
        let f = flags(&gate());
        assert_eq!(
            f,
            [
                "Next earnings date unknown.",
                "Earnings in 3 trading days, inside the holding period."
            ]
        );
        assert_eq!(verdict(&gate()).as_deref(), Some("Fail"));
    }

    #[test]
    fn absent_values_are_dashes_and_timestamps_shorten() {
        assert_eq!(money_cell(&None), "—");
        assert_eq!(money_cell(&Some("100.00".into())), "100.00");
        assert_eq!(utc_minute("2026-10-02T20:00:00Z"), "2026-10-02 20:00 UTC");
        assert_eq!(utc_minute("garbage"), "garbage");
        assert_eq!(
            expiry_cell("analyzed", "2026-10-02T20:00:00Z"),
            "2026-10-02 20:00 UTC"
        );
        assert_eq!(expiry_cell("rejected", "2026-10-02T20:00:00Z"), "—");
    }

    #[test]
    fn levels_fall_back_to_the_proposed_idea() {
        let idea = Some(json!({"entry": "161.00"}));
        assert_eq!(level(&Some("100".into()), &idea, "entry"), "100");
        assert_eq!(level(&None, &idea, "entry"), "161.00");
        assert_eq!(level(&None, &idea, "stop"), "—");
        assert_eq!(level(&None, &None, "entry"), "—");
    }

    #[test]
    fn text_fields_and_lists() {
        let idea =
            Some(json!({"rationale": "Breakout.", "key_risks": ["a", "b"], "invalidation": "  "}));
        assert_eq!(idea_text(&idea, "rationale").as_deref(), Some("Breakout."));
        assert_eq!(idea_text(&idea, "invalidation"), None);
        assert_eq!(idea_list(&idea, "key_risks"), ["a", "b"]);
        assert!(malformed(&Some(json!({"malformed": ["missing field entry"]}))).len() == 1);
    }
}
