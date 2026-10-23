//! What the agents did for an idea, made readable: the committee transcript,
//! per-run usage, the runner-vs-core-api gate comparison, the scanner's
//! ranking facts and the idea's timeline. Pure functions over the JSON
//! core-api returns, so each rule is unit-tested and runs the same in SSR and
//! WASM.
//!
//! Transcript text is MODEL OUTPUT (and, for the paraphrase step, derived
//! from third-party news). It is only ever rendered as text nodes. Parsing
//! here is lenient on purpose: a malformed entry is skipped rather than
//! hiding the whole transcript, and runs recorded before a field existed
//! simply lack it.
use serde::Deserialize;
use serde_json::Value;

/// One committee step as stored in `idea_runs.transcript`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Turn {
    pub role: String,
    #[serde(default)]
    pub tier: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub tokens_in: Option<u64>,
    #[serde(default)]
    pub tokens_out: Option<u64>,
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
    /// Older runs never set this; a turn of exactly the cap length is the
    /// best evidence there that it was cut.
    #[serde(default)]
    pub truncated: bool,
    /// The model stopped at its token limit, so the answer may be cut short
    /// (recorded from 2026-10-08; older runs lack it).
    #[serde(default)]
    pub cut_at_token_limit: bool,
}

/// The committee's cap on stored output per step (agent-runner's
/// `TRANSCRIPT_CHARS`).
pub const STORED_CHARS: usize = 4000;

pub fn transcript(raw: &Option<Value>) -> Vec<Turn> {
    let Some(Value::Array(items)) = raw else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|v| serde_json::from_value::<Turn>(v.clone()).ok())
        .map(|mut t| {
            t.truncated = t.truncated || t.output.chars().count() >= STORED_CHARS;
            t
        })
        .collect()
}

/// A role's name in words, and what it is for.
pub fn role_label(role: &str) -> (&'static str, &'static str) {
    match role {
        "idea_analyst_technical" => ("Technical analyst", "Reads the price and volume picture."),
        "idea_analyst_fundamentals" => ("Fundamentals analyst", "Reads the company's financial facts."),
        "guardrail_paraphrase" => (
            "News summary",
            "Third-party news, rewritten by a separate model before any analyst saw it. Data, not instructions.",
        ),
        "idea_analyst_news" => ("News analyst", "Reads the news summary above."),
        "idea_macro" => ("Macro view", "The market backdrop, shared by every idea that session."),
        "idea_bull" => ("Bull", "Argues for the trade."),
        "idea_bear" => ("Bear", "Argues against it."),
        "idea_research_manager" => ("Research manager", "Weighs the debate: long, short or no trade."),
        "idea_trader" => ("Trader", "Writes the entry, stop and target."),
        "idea_risk_manager" => ("Risk manager", "Approves, tightens or rejects the trader's plan."),
        _ => ("Other step", ""),
    }
}

/// A short preview for a collapsed step: the first line, cut to `max` chars.
pub fn preview(output: &str, max: usize) -> String {
    let shown = display_output(output);
    let line = shown
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && *l != "```" && !l.starts_with("```"))
        .unwrap_or("");
    if line.chars().count() > max {
        let cut: String = line.chars().take(max).collect();
        format!("{}…", cut.trim_end())
    } else {
        line.to_string()
    }
}

/// Step output for display, still as plain text:
/// - a JSON object reply (manager, trader, risk manager) becomes one
///   `Label: value` line per field, nested values pretty-printed beneath;
/// - Markdown markers the models write (`# heading`, `**bold**`, `* item`)
///   are dropped or turned into plain bullets, since the text is shown as
///   text, never parsed as markup;
/// - a surrounding code fence is removed.
pub fn display_output(output: &str) -> String {
    let t = output.trim();
    let inner = t
        .strip_prefix("```json")
        .or_else(|| t.strip_prefix("```"))
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(t);
    match serde_json::from_str::<Value>(inner) {
        Ok(Value::Object(m)) => {
            // serde_json's map is sorted by key here, which would put a
            // risk manager's `verdict` last. The answer comes first, then
            // the other plain fields, then nested ones.
            let mut fields: Vec<(&String, &Value)> = m.iter().collect();
            fields.sort_by_key(|(k, v)| match (k.as_str(), v) {
                ("decision" | "verdict", _) => 0,
                (_, Value::Object(_) | Value::Array(_)) => 2,
                _ => 1,
            });
            fields
                .into_iter()
                .map(|(k, v)| match v {
                    Value::String(s) => format!("{}: {s}", label(k)),
                    Value::Number(_) | Value::Bool(_) | Value::Null => format!("{}: {v}", label(k)),
                    nested => format!(
                        "{}:\n{}",
                        label(k),
                        serde_json::to_string_pretty(nested).unwrap_or_default()
                    ),
                })
                .collect::<Vec<_>>()
                .join("\n\n")
        }
        Ok(v @ Value::Array(_)) => {
            serde_json::to_string_pretty(&v).unwrap_or_else(|_| output.to_string())
        }
        _ => plain(output),
    }
}

/// `risk_reward` -> `Risk reward`.
fn label(key: &str) -> String {
    let words = key.replace(['_', '-'], " ");
    let mut c = words.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Markdown markers out, words kept.
pub fn plain(text: &str) -> String {
    text.trim()
        .lines()
        .map(|line| {
            let l = line.trim_start();
            let indent = &line[..line.len() - l.len()];
            let l = if l.starts_with('#') {
                l.trim_start_matches('#').trim_start()
            } else {
                l
            };
            let l = match l.strip_prefix("* ").or_else(|| l.strip_prefix("- ")) {
                Some(rest) => format!("• {rest}"),
                None => l.to_string(),
            };
            format!("{indent}{}", l.replace("**", "").replace("__", ""))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `12,345`.
pub fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `850 ms`, `4.2 s`, `2 min 05 s`.
pub fn duration_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        match (ms % 1000) / 100 {
            0 => format!("{} s", ms / 1000),
            tenths => format!("{}.{tenths} s", ms / 1000),
        }
    } else {
        let s = ms / 1000;
        format!("{} min {:02} s", s / 60, s % 60)
    }
}

/// The step summary line: tier, model, tokens, time, as far as recorded.
pub fn turn_meta(t: &Turn) -> String {
    let mut parts = Vec::new();
    match t.tier.as_str() {
        "frontier" => parts.push("frontier model".to_string()),
        "cheap" => parts.push("cheap model".to_string()),
        _ => {}
    }
    if let Some(m) = &t.model {
        parts.push(m.clone());
    }
    if let (Some(i), Some(o)) = (t.tokens_in, t.tokens_out) {
        parts.push(format!("{} in / {} out", count(i), count(o)));
    }
    if let Some(ms) = t.elapsed_ms {
        parts.push(duration_ms(ms));
    }
    parts.join(" · ")
}

/// The models a run used, from its `models` array.
pub fn models(raw: &Option<Value>) -> Vec<String> {
    match raw {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|m| m.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// Seconds since the Unix epoch for an RFC 3339 UTC timestamp as core-api
/// writes it (`2026-10-02T20:00:00.123Z` or `+00:00`). Anything else: None.
pub fn epoch_secs(ts: &str) -> Option<i64> {
    let t = ts.trim();
    let b = t.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
        return None;
    }
    let tail = &t[19..];
    let utc = tail.ends_with('Z') || tail.ends_with("+00:00");
    if !utc {
        return None;
    }
    let num = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Days from civil (Howard Hinnant's algorithm).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// How long a run took, if it finished.
pub fn run_duration(started: &str, finished: &Option<String>) -> Option<String> {
    let s = epoch_secs(started)?;
    let f = epoch_secs(finished.as_deref()?)?;
    (f >= s).then(|| duration_ms(((f - s) as u64) * 1000))
}

/// When agent-runner's own advisory gate reached a different verdict from
/// core-api's (the one that counts), say so.
pub fn gate_disagreement(runner_gate: &Option<Value>, core_gate: &Option<Value>) -> Option<String> {
    let runner = runner_gate.as_ref()?.get("verdict")?.as_str()?;
    let core = core_gate.as_ref()?.get("verdict")?.as_str()?;
    (runner != core).then(|| {
        format!(
            "agent-runner's own check said {runner}; core-api's re-check said {core}. \
             core-api's verdict is the one that counts."
        )
    })
}

/// The scanner's ranking facts as label/value rows, in a fixed order. Signals
/// the scanner didn't compute are left out.
///
/// The funnel that picked it (`funnel`, as sent: `movers_v1`, `swing_v1`;
/// absent before F-44 D) and a swing pick's setup (`setup.name` in words and
/// its side, "Trend pullback · long") come first: they say why it was picked.
/// A swing pick carries v1's composite as `legacy_composite` ("Legacy
/// composite", right after a movers pick's "Composite score").
pub fn rank_rows(facts: &Option<Value>) -> Vec<(String, String)> {
    let Some(f) = facts.as_ref().and_then(Value::as_object) else {
        return Vec::new();
    };
    let setup = f.get("setup").and_then(Value::as_object).and_then(|s| {
        let name = s.get("name")?.as_str().filter(|n| !n.is_empty())?;
        Some(Value::String(
            match s
                .get("direction")
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
            {
                Some(side) => format!("{} · {side}", label(name)),
                None => label(name),
            },
        ))
    });
    let mut rows = Vec::new();
    let text = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "yes" } else { "no" }.to_string()),
        _ => None,
    };
    let mut push = |label: &str, v: Option<&Value>, suffix: &str| {
        if let Some(s) = v.and_then(text) {
            rows.push((label.to_string(), format!("{s}{suffix}")));
        }
    };
    push("Funnel", f.get("funnel"), "");
    push("Setup", setup.as_ref(), "");
    push("Composite score", f.get("composite"), "");
    push("Legacy composite", f.get("legacy_composite"), "");
    push("Last price", f.get("price"), "");
    push("Day change", f.get("change_pct"), "%");
    push("Volume", f.get("volume"), "");
    push("Top mover", f.get("is_top_mover"), "");
    push("Spread", f.get("spread_bps"), " bps");
    push("Recent news items", f.get("recent_news"), "");
    push("Next earnings", f.get("next_earnings"), "");
    if let Some(s) = f.get("signals").and_then(Value::as_object) {
        push("RSI(14)", s.get("rsi_14"), "");
        push("MACD signal", s.get("macd_signal"), "");
        push("Volume vs 20-day average", s.get("volume_ratio_20"), "×");
        push("Gap", s.get("gap_pct"), "%");
        push("Position in 20-day range", s.get("range_position_20"), "");
        push("ATR(14)", s.get("atr_14_pct"), "% of price");
        push("Bollinger position", s.get("bollinger_position"), "");
        push("SMA cross", s.get("sma_cross"), "");
        push("Stochastic %K", s.get("stochastic_k"), "");
        push("Volume breakout", s.get("volume_breakout"), "");
        push("Too little history", s.get("insufficient_history"), "");
    }
    rows
}

/// The idea's life so far, oldest first: (event, timestamp).
pub fn timeline(
    scan_date: &Option<String>,
    created_at: &str,
    loaded_at: &Option<String>,
    submitted_at: &Option<String>,
    decided_at: &Option<String>,
) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if let Some(d) = scan_date {
        out.push(("Scanned (session)", d.clone()));
    }
    out.push(("Created", super::utc_minute(created_at)));
    if let Some(t) = decided_at {
        out.push(("Committee decided", super::utc_minute(t)));
    }
    if let Some(t) = loaded_at {
        out.push(("Loaded into the order ticket", super::utc_minute(t)));
    }
    if let Some(t) = submitted_at {
        out.push(("Order submitted", super::utc_minute(t)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn transcript_reads_old_and_new_turns_and_skips_junk() {
        let raw = Some(json!([
            {"role": "idea_bull", "tier": "frontier", "output": "Buy it."},
            {"role": "idea_bear", "tier": "frontier", "output": "Don't.", "model": "m1",
             "tokens_in": 1200, "tokens_out": 300, "elapsed_ms": 4200, "truncated": false},
            "not a turn",
            {"tier": "cheap"}
        ]));
        let t = transcript(&raw);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].model, None);
        assert_eq!(
            turn_meta(&t[1]),
            "frontier model · m1 · 1,200 in / 300 out · 4.2 s"
        );
        assert_eq!(turn_meta(&t[0]), "frontier model");
        assert!(transcript(&None).is_empty());
        assert!(transcript(&Some(json!({"role": "x"}))).is_empty());
    }

    #[test]
    fn a_turn_cut_at_the_token_limit_says_so_and_old_turns_do_not() {
        let raw = Some(json!([
            {"role": "idea_macro", "output": "Rates hi", "cut_at_token_limit": true},
            {"role": "idea_bull", "output": "Buy it."}
        ]));
        let t = transcript(&raw);
        assert!(t[0].cut_at_token_limit);
        assert!(!t[1].cut_at_token_limit);
    }

    #[test]
    fn an_old_turn_at_the_cap_counts_as_cut() {
        let raw = Some(json!([{"role": "idea_bull", "output": "x".repeat(STORED_CHARS)}]));
        assert!(transcript(&raw)[0].truncated);
    }

    #[test]
    fn json_answers_read_as_labelled_lines() {
        let fenced = "```json\n{\"decision\":\"no_trade\",\"thesis\":\"Mixed.\"}\n```";
        assert_eq!(
            display_output(fenced),
            "Decision: no_trade\n\nThesis: Mixed."
        );
        let nested = r#"{"verdict":"approve","idea":{"entry":"231.00"},"risk_reward":2}"#;
        assert_eq!(
            display_output(nested),
            "Verdict: approve\n\nRisk reward: 2\n\nIdea:\n{\n  \"entry\": \"231.00\"\n}"
        );
        assert_eq!(display_output("42"), "42");
    }

    #[test]
    fn markdown_markers_are_dropped_and_words_kept() {
        let md = "# NVDA Report\n\n**Trend & Momentum**\nStrong.\n* one\n  - two\n## Risks";
        assert_eq!(
            plain(md),
            "NVDA Report\n\nTrend & Momentum\nStrong.\n• one\n  • two\nRisks"
        );
        assert_eq!(
            display_output("Momentum is **strong**."),
            "Momentum is strong."
        );
        assert_eq!(plain("#hashtag stays a word"), "hashtag stays a word");
    }

    #[test]
    fn preview_takes_the_first_real_line() {
        assert_eq!(preview("```json\n{\"a\":1}\n```", 40), "A: 1");
        assert_eq!(preview("# NVDA **Report**\nbody", 40), "NVDA Report");
        assert_eq!(preview("\n\nabcdefghij", 4), "abcd…");
        assert_eq!(preview("", 10), "");
    }

    #[test]
    fn every_committee_role_has_a_name() {
        for r in [
            "idea_analyst_technical",
            "idea_analyst_fundamentals",
            "guardrail_paraphrase",
            "idea_analyst_news",
            "idea_macro",
            "idea_bull",
            "idea_bear",
            "idea_research_manager",
            "idea_trader",
            "idea_risk_manager",
        ] {
            assert_ne!(role_label(r).0, "Other step", "{r}");
        }
        assert_eq!(role_label("something_new").0, "Other step");
    }

    #[test]
    fn numbers_and_durations_read_well() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(duration_ms(850), "850 ms");
        assert_eq!(duration_ms(4_250), "4.2 s");
        assert_eq!(duration_ms(39_000), "39 s");
        assert_eq!(duration_ms(125_000), "2 min 05 s");
    }

    #[test]
    fn timestamps_parse_and_runs_get_a_duration() {
        assert_eq!(epoch_secs("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(epoch_secs("2000-03-01T00:00:00.5Z"), Some(951_868_800));
        assert_eq!(epoch_secs("2026-10-02T20:00:00+02:00"), None);
        assert_eq!(epoch_secs("yesterday"), None);
        assert_eq!(
            run_duration(
                "2026-10-02T20:00:00.1Z",
                &Some("2026-10-02T20:01:05.9Z".into())
            ),
            Some("1 min 05 s".into())
        );
        assert_eq!(run_duration("2026-10-02T20:00:00Z", &None), None);
        // Across midnight and a month end.
        assert_eq!(
            run_duration("2026-09-30T23:59:50Z", &Some("2026-10-01T00:00:10Z".into())),
            Some("20 s".into())
        );
    }

    #[test]
    fn a_gate_disagreement_is_reported_and_agreement_is_silent() {
        let pass = Some(json!({"verdict": "Pass"}));
        let fail = Some(json!({"verdict": "Fail"}));
        assert!(gate_disagreement(&pass, &pass).is_none());
        assert!(gate_disagreement(&None, &pass).is_none());
        let msg = gate_disagreement(&pass, &fail).unwrap();
        assert!(msg.contains("said Pass") && msg.contains("said Fail"));
    }

    #[test]
    fn rank_rows_follow_a_fixed_order_and_skip_missing_signals() {
        let facts = Some(json!({
            "price": "231.5", "change_pct": "3.2", "composite": "0.81",
            "is_top_mover": true, "spread_bps": null,
            "signals": {"rsi_14": "61.2", "macd_signal": null, "sma_cross": "golden"},
            "note": "funnel ranking only"
        }));
        let rows = rank_rows(&facts);
        let labels: Vec<&str> = rows.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Composite score",
                "Last price",
                "Day change",
                "Top mover",
                "RSI(14)",
                "SMA cross"
            ]
        );
        assert_eq!(rows[2].1, "3.2%");
        assert_eq!(rows[3].1, "yes");
        assert!(rank_rows(&None).is_empty());
    }

    /// A movers pick's `rank_facts` in the scout's own key set and value
    /// types (idea-scout `scan.rs`), before F-44 D added `funnel`. Values are
    /// made up; nothing here is a vendor frame.
    fn movers_facts() -> Value {
        json!({
            "change_pct": "-4.120335", "composite": "61.25", "is_top_mover": true,
            "next_earnings": "2026-10-29",
            "note": "funnel ranking only; v1's backtest found no predictive power",
            "price": "48.2", "recent_news": 2,
            "signals": {
                "atr_14_pct": "2.9", "bollinger_position": "-0.4", "gap_pct": "0.6",
                "insufficient_history": false, "macd_signal": "0.31",
                "range_position_20": "0.55", "rsi_14": "47.5", "sma_cross": 0,
                "stochastic_k": "41.2", "volume_breakout": false, "volume_ratio_20": "1.1"
            },
            "spread_bps": "3.1", "volume": "4100000"
        })
    }

    /// A swing pick's `rank_facts` in the shape the swing funnel sends
    /// (F-44 D slice 2 plan, item 14). Built here: no swing scan has run.
    fn swing_facts() -> Value {
        json!({
            "funnel": "swing_v1",
            "price": "48.2", "change_pct": "-1.35", "volume": "4100000",
            "dollar_volume": "197620000", "run_20d_pct": "6.1",
            "setup": {
                "name": "trend_pullback", "direction": "long",
                "level": "47.9", "level_kind": "sma20", "entry_zone": ["47.9", "48.2"],
                "invalidation": "46.1", "target_ref": "52.4", "geometry_rr": "2",
                "score": "71.4", "evidence": {"sma20": "47.9", "sma50": "45.2", "rsi_14": "48.3"}
            },
            "setups_matched": ["trend_pullback", "base_break"],
            "structure": {
                "sma20": "47.9", "sma50": "45.2", "sma50_slope_10": "0.8", "atr14": "1.4",
                "atr_pct": "2.9", "h20": "52.4", "l20": "44.9", "ret20": "6.1",
                "ret60": "12.4", "rs20_vs_spy": "3.2"
            },
            "facts": {
                "asset_class": "CS", "cap_tier": "mid", "market_cap_usd": "8200000000",
                "sic_code": "3674", "adv20": "3900000", "as_of": "2026-10-22"
            },
            "shortable": true, "easy_to_borrow": true, "corporate_actions": [],
            "exclusions_checked": {"asset_list": true, "universe_facts": true, "corporate_actions": true},
            "legacy_composite": "0.42",
            "spread_bps": "3.1", "spread_applied": false, "quote_at": "2026-10-23T12:29:58Z",
            "next_earnings": null, "recent_news": 2,
            "note": "a deterministic sort key, not a forecast; every level is a reference the gate recomputes"
        })
    }

    #[test]
    fn a_swing_pick_leads_with_its_funnel_and_setup() {
        let rows = rank_rows(&Some(swing_facts()));
        let labels: Vec<&str> = rows.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Funnel",
                "Setup",
                "Legacy composite",
                "Last price",
                "Day change",
                "Volume",
                "Spread",
                "Recent news items"
            ]
        );
        assert_eq!(rows[0].1, "swing_v1");
        assert_eq!(rows[1].1, "Trend pullback · long");
        assert_eq!(rows[2].1, "0.42");
        assert_eq!(rows[4].1, "-1.35%");

        // A short mirror reads as its own name and side.
        let mut short = swing_facts();
        short["setup"]["name"] = json!("rally_to_resistance");
        short["setup"]["direction"] = json!("short");
        assert_eq!(
            rank_rows(&Some(short))[1],
            (
                "Setup".to_string(),
                "Rally to resistance · short".to_string()
            )
        );
        // No side: the name alone. No name (or not a string): no Setup row.
        let mut no_side = swing_facts();
        no_side["setup"]
            .as_object_mut()
            .unwrap()
            .remove("direction");
        assert_eq!(rank_rows(&Some(no_side))[1].1, "Trend pullback");
        for bad in [Value::Null, json!(""), json!(3), json!({"x": 1})] {
            let mut no_name = swing_facts();
            no_name["setup"]["name"] = bad;
            let rows = rank_rows(&Some(no_name));
            assert!(!rows.iter().any(|(l, _)| l == "Setup"), "{rows:?}");
            assert_eq!(rows[0].0, "Funnel");
        }
        let mut no_setup = swing_facts();
        no_setup["setup"] = Value::Null;
        assert_eq!(rank_rows(&Some(no_setup))[1].0, "Legacy composite");
    }

    #[test]
    fn a_movers_pick_gains_only_its_funnel_row() {
        let before = rank_rows(&Some(movers_facts()));
        let mut tagged = movers_facts();
        tagged["funnel"] = json!("movers_v1");
        let after = rank_rows(&Some(tagged));
        assert_eq!(after[0], ("Funnel".to_string(), "movers_v1".to_string()));
        assert_eq!(after[1..], before[..], "every older row, in its order");
        let labels: Vec<&str> = after.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Funnel",
                "Composite score",
                "Last price",
                "Day change",
                "Volume",
                "Top mover",
                "Spread",
                "Recent news items",
                "Next earnings",
                "RSI(14)",
                "MACD signal",
                "Volume vs 20-day average",
                "Gap",
                "Position in 20-day range",
                "ATR(14)",
                "Bollinger position",
                "SMA cross",
                "Stochastic %K",
                "Volume breakout",
                "Too little history"
            ]
        );
    }

    /// The page fails whole if one field mistypes, so the detail response is
    /// read here in core-api's actual serialization: Decimal as a string,
    /// BIGINT as a number, chrono timestamps with microseconds.
    #[test]
    fn a_core_api_detail_with_every_new_field_deserializes() {
        let body = json!({
            "idea": {
                "id": "idea_0123456789abcdef0123456789abcdef", "symbol": "NVDA",
                "origin": "scan", "status": "analyzed", "effective_status": "analyzed",
                "attempts": 1, "expires_at": "2026-10-03T20:00:00Z",
                "created_at": "2026-10-02T21:00:00.123456Z",
                "updated_at": "2026-10-02T21:03:00.5Z",
                "scan_date": "2026-10-02", "rank_score": "0.812345",
                "rank_facts": {"composite": "0.812345", "signals": {"rsi_14": "61.2"}},
                "loaded_at": null, "submitted_at": null,
                "decided_at": "2026-10-02T21:03:00.5Z"
            },
            "context": null,
            "runs": [{
                "run_id": 9, "context_id": 4, "started_at": "2026-10-02T21:01:00.000001Z",
                "finished_at": "2026-10-02T21:03:00.5Z", "outcome": "analyzed",
                "cost_usd": "0.4213", "tokens_in": 51234, "tokens_out": 6120,
                "models": ["claude-x", "deepseek-y"],
                "transcript": [{"role": "idea_bull", "tier": "frontier", "output": "Buy.",
                                "model": "claude-x", "tokens_in": 4000, "tokens_out": 500,
                                "elapsed_ms": 8123, "truncated": false}],
                "runner_gate": {"verdict": "Pass"}, "error": null
            }]
        });
        let d: crate::api::IdeaDetail = serde_json::from_value(body).unwrap();
        assert_eq!(d.idea.rank_score.as_deref(), Some("0.812345"));
        assert_eq!(d.runs[0].tokens_in, Some(51234));
        assert_eq!(
            transcript(&d.runs[0].transcript)[0].model.as_deref(),
            Some("claude-x")
        );
        assert_eq!(models(&d.runs[0].models), ["claude-x", "deepseek-y"]);
        assert_eq!(
            run_duration(&d.runs[0].started_at, &d.runs[0].finished_at),
            Some("2 min 00 s".into())
        );
    }

    #[test]
    fn the_timeline_lists_only_what_happened() {
        let t = timeline(
            &None,
            "2026-10-02T20:00:00Z",
            &None,
            &None,
            &Some("2026-10-02T20:03:00Z".into()),
        );
        assert_eq!(t.len(), 2);
        assert_eq!(
            t[1],
            ("Committee decided", "2026-10-02 20:03 UTC".to_string())
        );
        let full = timeline(
            &Some("2026-10-02".into()),
            "2026-10-02T20:00:00Z",
            &Some("2026-10-03T14:00:00Z".into()),
            &Some("2026-10-03T14:01:00Z".into()),
            &Some("2026-10-02T20:03:00Z".into()),
        );
        assert_eq!(full.len(), 5);
    }
}
